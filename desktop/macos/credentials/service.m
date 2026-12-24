#import "protocol.h"

// Only Tuka instance and database keys, never a general-purpose keychain API.
static OSStatus handle(xpc_object_t request, xpc_object_t reply) {
    const char *service = xpc_dictionary_get_string(request, "service");
    const char *account = xpc_dictionary_get_string(request, "account");
    const char *op = xpc_dictionary_get_string(request, "op");
    const char prefix[] = "Tuka.instances.";
    const char hex[] = "0123456789abcdef";
    if (!op || !service || !account) return errSecParam;
    bool database = !strcmp(service, "Tuka.database");
    if (database) {
        if (strlen(account) != 32 || strspn(account, hex) != 32) return errSecParam;
    } else if (strncmp(service, prefix, strlen(prefix)) || strlen(service) != strlen(prefix) + 64 ||
        strspn(service + strlen(prefix), hex) != 64 ||
        strlen(account) != 97 || strspn(account, hex) != 32 ||
        account[32] != '-' || strspn(account + 33, hex) != 64) return errSecParam;

    NSDictionary *key = @{
        (__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
        (__bridge id)kSecAttrService: @(service),
        (__bridge id)kSecAttrAccount: @(account),
    };
    if (!strcmp(op, "remove")) {
        OSStatus status = SecItemDelete((__bridge CFDictionaryRef)key);
        return status == errSecItemNotFound ? errSecSuccess : status;
    }
    NSMutableDictionary *query = [key mutableCopy];
    if (!strcmp(op, "store")) {
        size_t length = 0;
        const void *data = xpc_dictionary_get_data(request, "value", &length);
        if (!data || !length || (database && length != 32)) return errSecParam;
        NSDictionary *value = @{(__bridge id)kSecValueData: [NSData dataWithBytes:data length:length]};
        [query addEntriesFromDictionary:value];
        OSStatus status = SecItemAdd((__bridge CFDictionaryRef)query, NULL);
        if (status != errSecDuplicateItem) return status;
        return SecItemUpdate((__bridge CFDictionaryRef)key, (__bridge CFDictionaryRef)value);
    }
    bool probe = !strcmp(op, "probe");
    if (!probe && strcmp(op, "load")) return errSecParam;
    query[(__bridge id)kSecReturnData] = @YES;
    CFTypeRef result = NULL;
    // The existing file-based login keychain uses a process-wide UI flag.
    // All requests run on one serial queue in this dedicated process.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    OSStatus status = SecKeychainSetUserInteractionAllowed(!probe);
    if (status != errSecSuccess) return status;
    status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &result);
    if (probe) SecKeychainSetUserInteractionAllowed(true);
#pragma clang diagnostic pop
    NSData *value = CFBridgingRelease(result);
    if (status == errSecSuccess) {
        if (!value.length || (database && value.length != 32)) return errSecDecode;
        xpc_dictionary_set_data(reply, "value", value.bytes, value.length);
    }
    return status;
}

static void accept_peer(xpc_connection_t peer, xpc_endpoint_t endpoint) {
    if (!require_peer(peer, TUKA_APP_ID)) {
        xpc_connection_cancel(peer);
        return;
    }
    xpc_connection_set_event_handler(peer, ^(xpc_object_t request) {
        @autoreleasepool {
            if (xpc_get_type(request) != XPC_TYPE_DICTIONARY) return;
            xpc_object_t reply = xpc_dictionary_create_reply(request);
            if (!reply) return;
            if (endpoint) {
                xpc_dictionary_set_value(reply, "endpoint", endpoint);
            } else {
                xpc_dictionary_set_int64(reply, "status", handle(request, reply));
            }
            xpc_connection_send_message(xpc_dictionary_get_remote_connection(request), reply);
        }
    });
    xpc_connection_activate(peer);
}

static xpc_connection_t listener;
static xpc_endpoint_t endpoint;

static void start_listener(void) {
    dispatch_queue_t queue = dispatch_queue_create(TUKA_SERVICE_ID, DISPATCH_QUEUE_SERIAL);
    listener = xpc_connection_create(NULL, queue);
    xpc_connection_set_event_handler(listener, ^(xpc_object_t peer) {
        if (xpc_get_type(peer) == XPC_TYPE_CONNECTION) {
            xpc_connection_set_target_queue(peer, queue);
            accept_peer(peer, NULL);
        }
    });
    xpc_connection_activate(listener);
    endpoint = xpc_endpoint_create(listener);
}

static void accept_hello(xpc_connection_t peer) {
    @autoreleasepool {
        static dispatch_once_t once;
        dispatch_once(&once, ^{ start_listener(); });
        accept_peer(peer, endpoint);
    }
}

int main(void) {
    xpc_main(accept_hello);
}
