#import "protocol.h"

static xpc_object_t exchange(xpc_connection_t peer, xpc_object_t request, int seconds) {
    if (!require_peer(peer, TUKA_SERVICE_ID)) {
        xpc_connection_cancel(peer);
        return nil;
    }
    xpc_connection_set_event_handler(peer, ^(xpc_object_t event) { (void)event; });
    xpc_connection_activate(peer);
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block xpc_object_t reply = nil;
    xpc_connection_send_message_with_reply(peer, request, NULL, ^(xpc_object_t result) {
        if (xpc_get_type(result) == XPC_TYPE_DICTIONARY) reply = result;
        dispatch_semaphore_signal(ready);
    });
    long timeout = dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, seconds * NSEC_PER_SEC));
    xpc_connection_cancel(peer);
    return timeout ? nil : reply;
}

// Called on a blocking worker. The caller owns the returned malloc buffer.
int32_t tuka_credential(const char *op, const char *service, const char *account,
                        const void *value, size_t length, void **out, size_t *out_length) {
    @autoreleasepool {
        // Signing requirements check *incoming* messages. Authenticate a
        // capability first, before sending even a store to the service.
        xpc_object_t hello = exchange(xpc_connection_create(TUKA_SERVICE_ID, NULL),
                                      xpc_dictionary_create_empty(), 5);
        xpc_object_t endpoint = hello ? xpc_dictionary_get_value(hello, "endpoint") : nil;
        if (!endpoint || xpc_get_type(endpoint) != XPC_TYPE_ENDPOINT) return errSecNotAvailable;
        xpc_object_t request = xpc_dictionary_create_empty();
        xpc_dictionary_set_string(request, "op", op);
        xpc_dictionary_set_string(request, "service", service);
        xpc_dictionary_set_string(request, "account", account);
        if (length) xpc_dictionary_set_data(request, "value", value, length);
        xpc_object_t reply = exchange(xpc_connection_create_from_endpoint(endpoint), request,
                                      !strcmp(op, "probe") ? 5 : 120);
        xpc_object_t status = reply ? xpc_dictionary_get_value(reply, "status") : nil;
        if (!status || xpc_get_type(status) != XPC_TYPE_INT64) return errSecNotAvailable;
        int32_t code = (int32_t)xpc_int64_get_value(status);
        if (code || (strcmp(op, "load") && strcmp(op, "probe"))) return code;
        const void *data = xpc_dictionary_get_data(reply, "value", out_length);
        if (!data || !*out_length) return errSecDecode;
        *out = malloc(*out_length);
        if (!*out) return errSecAllocate;
        memcpy(*out, data, *out_length);
        return errSecSuccess;
    }
}
