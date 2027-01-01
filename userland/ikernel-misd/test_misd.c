/* SPDX-License-Identifier: MIT
 * oneios-misd's protocol over real XPC connections, on macOS (nothing is published on the Mac's dynamic store):
 *   clang -fblocks -Wall -Wextra -Werror -o out/test_misd userland/ikernel-misd/test_misd.c \
 *       -framework CoreFoundation && out/test_misd
 */
#define MISD_TEST
#include <CoreFoundation/CoreFoundation.h>
#include <errno.h>
#include <notify.h>
#include <stdlib.h>
#include <sys/sysctl.h>
#include <xpc/xpc.h>

typedef CFTypeRef StoreRef;
static CFDictionaryRef published;
static int publications;
static dispatch_semaphore_t left; /* signalled by the publication after `watch` */
static int watch = -1;

static StoreRef store_create(CFAllocatorRef a, CFStringRef name, void *b, void *c) {
    (void)a, (void)b, (void)c;
    return CFRetain(name);
}

static Boolean store_set(StoreRef store, CFStringRef key, CFPropertyListRef value) {
    (void)store, (void)key;
    if (published) CFRelease(published);
    published = CFRetain(value);
    if (publications++ == watch) dispatch_semaphore_signal(left);
    return true;
}

#define LOW_POWER_KEY "org.oneios.test.lowpowermode" /* never the Mac's own */
static int low_power_says = -1, low_power_calls, low_power_error;
static dispatch_semaphore_t low_power_said;
static int say_low_power(const char *name, void *old, size_t *old_size, void *value, size_t size) {
    if (strcmp(name, "kern.oneios_low_power") || old || old_size || size != 4) abort();
    low_power_calls++;
    if (!low_power_error) low_power_says = *(int *)value;
    dispatch_semaphore_signal(low_power_said);
    return low_power_error ? (errno = low_power_error, -1) : 0;
}
#define sysctlbyname say_low_power

#include "oneios-misd.c"

#define CHECK(x) ((x) ? (void)0 : (fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x), exit(1)))

static xpc_connection_t connect_to(xpc_connection_t listener) {
    xpc_endpoint_t endpoint = xpc_endpoint_create(listener);
    xpc_connection_t c = xpc_connection_create_from_endpoint(endpoint);
    xpc_connection_set_event_handler(c, ^(xpc_object_t e) { (void)e; });
    xpc_connection_resume(c);
    xpc_release(endpoint);
    return c;
}

static xpc_object_t ask(xpc_connection_t c, uint64_t key, void (^fill)(xpc_object_t)) {
    xpc_object_t m = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_uint64(m, "xpcKey", key);
    if (fill) fill(m);
    xpc_object_t reply = xpc_connection_send_message_with_reply_sync(c, m);
    CHECK(xpc_get_type(reply) == XPC_TYPE_DICTIONARY);
    xpc_release(m);
    return reply;
}

static uint64_t result(xpc_connection_t c, uint64_t key, void (^fill)(xpc_object_t)) {
    return xpc_dictionary_get_uint64(ask(c, key, fill), "response");
}

static int number(CFDictionaryRef dict, const char *name) {
    CFStringRef key = CFStringCreateWithCString(NULL, name, kCFStringEncodingASCII);
    CFNumberRef n = CFDictionaryGetValue(dict, key);
    int v = -1;
    CHECK(n && CFNumberGetValue(n, kCFNumberIntType, &v));
    CFRelease(key);
    return v;
}

int main(void) {
    queue = dispatch_queue_create("misd", DISPATCH_QUEUE_SERIAL);
    __block bool may_ask = false;
    xpc_connection_t listener = xpc_connection_create(NULL, queue);
    xpc_connection_set_event_handler(listener, ^(xpc_object_t e) {
        if (xpc_get_type(e) == XPC_TYPE_CONNECTION) serve((xpc_connection_t)e, may_ask || allowed((xpc_connection_t)e));
    });
    xpc_connection_resume(listener);

    /* A program without the entitlement learns nothing and changes nothing. */
    xpc_connection_t stranger = connect_to(listener);
    CHECK(result(stranger, SET_STATE, ^(xpc_object_t m) { xpc_dictionary_set_uint64(m, "state", STATE_ON); }) == DENIED);
    xpc_object_t none = ask(stranger, GET_STATE, NULL);
    CHECK(!xpc_dictionary_get_value(none, "state") && state == STATE_OFF && publications == 0);

    may_ask = true;
    xpc_connection_t c = connect_to(listener);
    dispatch_semaphore_t told = dispatch_semaphore_create(0);
    xpc_connection_t inbox = xpc_connection_create(NULL, NULL);
    xpc_connection_set_event_handler(inbox, ^(xpc_object_t peer) {
        if (xpc_get_type(peer) != XPC_TYPE_CONNECTION) return;
        xpc_connection_set_event_handler((xpc_connection_t)peer, ^(xpc_object_t m) {
            if (xpc_get_type(m) != XPC_TYPE_DICTIONARY) return;
            CHECK(xpc_dictionary_get_uint64(m, "notification") == CHANGED);
            dispatch_semaphore_signal(told);
        });
        xpc_connection_resume((xpc_connection_t)peer);
    });
    xpc_connection_resume(inbox);
    dispatch_time_t (^soon)(void) = ^{ return dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC); };

    CHECK(result(c, CREATE, NULL) == FAILED);
    xpc_object_t made = ask(c, CREATE, ^(xpc_object_t m) {
        xpc_dictionary_set_value(m, "clientCommunication", xpc_endpoint_create(inbox));
    });
    CHECK(xpc_dictionary_get_uint64(made, "response") == OK && xpc_dictionary_get_string(made, "clientid"));

    /* The switch: stored, published, told. */
    CHECK(result(c, SET_STATE, ^(xpc_object_t m) { xpc_dictionary_set_uint64(m, "state", 7); }) == FAILED);
    CHECK(result(c, SET_STATE, ^(xpc_object_t m) { xpc_dictionary_set_uint64(m, "state", STATE_ON); }) == OK);
    CHECK(dispatch_semaphore_wait(told, soon()) == 0);
    CHECK(publications == 1 && number(published, "State") == STATE_ON && number(published, "Reason") == 0);
    CHECK(xpc_dictionary_get_uint64(ask(c, GET_STATE, NULL), "state") == STATE_ON);

    /* wifid's service on ap1 and its clients. */
    CHECK(result(c, START_SERVICE, NULL) == FAILED);
    CHECK(result(c, START_SERVICE, ^(xpc_object_t m) {
        xpc_object_t param = xpc_dictionary_create(NULL, NULL, 0);
        xpc_dictionary_set_string(param, "interfaceName", "ap1");
        xpc_dictionary_set_uint64(param, "deviceType", 3);
        xpc_dictionary_set_value(m, "interfaceParam", param);
    }) == OK);
    CFArrayRef inside = CFDictionaryGetValue(published, CFSTR("InternalInterfaces"));
    CHECK(CFArrayGetCount(inside) == 1 && CFEqual(CFArrayGetValueAtIndex(inside, 0), CFSTR("ap1")));
    void (^wifi)(xpc_object_t) = ^(xpc_object_t m) { xpc_dictionary_set_uint64(m, "hostType", 3); };
    CHECK(result(c, REMOVE_HOST, wifi) == FAILED && result(c, ADD_HOST, NULL) == FAILED);
    for (uint32_t i = 0; i < max_hosts; i++) CHECK(result(c, MORE_HOSTS, NULL) == OK && result(c, ADD_HOST, wifi) == OK);
    CHECK(result(c, ADD_HOST, wifi) == FAILED && result(c, MORE_HOSTS, NULL) == FAILED);
    CHECK(result(c, REMOVE_HOST, wifi) == OK);
    CFDictionaryRef counts = CFDictionaryGetValue(published, CFSTR("Hosts"));
    CHECK(number(counts, "Max") == 5 && number(counts, "Current") == 4);
    CHECK(number(CFDictionaryGetValue(counts, CFSTR("Type")), "AirPort") == 4);
    CHECK(xpc_dictionary_get_uint64(ask(c, GET_HOST_COUNT, NULL), "currentHosts") == 4);
    CHECK(!strcmp(xpc_dictionary_get_string(ask(c, GET_EXT_NAME, NULL), "extName"), "pdp_ip0"));
    CHECK(result(c, GET_PORTS, NULL) == FAILED && result(c, 1020, NULL) == FAILED);

    /* Off forgets the clients; a program that ends takes its service with it. */
    CHECK(result(c, SET_STATE, ^(xpc_object_t m) { xpc_dictionary_set_uint64(m, "state", STATE_OFF); }) == OK);
    CHECK(host_count() == 0);
    left = dispatch_semaphore_create(0);
    watch = publications;
    xpc_connection_cancel(c);
    CHECK(dispatch_semaphore_wait(left, soon()) == 0);
    CHECK(CFArrayGetCount(CFDictionaryGetValue(published, CFSTR("InternalInterfaces"))) == 0);
    /* Low Power Mode: as it is at the start, then each change, once; a refusal is tried again at the next one. */
    low_power_said = dispatch_semaphore_create(0);
    int setter;
    CHECK(notify_register_check(LOW_POWER_KEY, &setter) == NOTIFY_STATUS_OK);
    void (^set)(uint64_t) = ^(uint64_t on) { notify_set_state(setter, on); notify_post(LOW_POWER_KEY); };
    notify_set_state(setter, 1);
    watch_low_power();
    CHECK(dispatch_semaphore_wait(low_power_said, soon()) == 0 && low_power_says == 1);
    set(1);
    set(0);
    CHECK(dispatch_semaphore_wait(low_power_said, soon()) == 0 && low_power_says == 0 && low_power_calls == 2);
    low_power_error = EPERM;
    set(1);
    CHECK(dispatch_semaphore_wait(low_power_said, soon()) == 0 && low_power_says == 0);
    low_power_error = 0;
    set(1);
    CHECK(dispatch_semaphore_wait(low_power_said, soon()) == 0 && low_power_says == 1);
    puts("oneios-misd: all tests passed");
    return 0;
}
