/* SPDX-License-Identifier: MIT
 *
 * oneios-misd: iOS's Internet Sharing service (`com.apple.MobileInternetSharing`) on iKernel.
 *
 * Apple's misd owns a kernel bridge, pf, bootpd and a tethering bearer of the modem. None of these exist here: the
 * access point, DHCP, DNS and NAT are Linux's (runtime/xnuhost/src/ikernel_host/hotspot.rs), and the only thing iOS
 * still needs from the service is the switch itself. Settings and Control Center set its state through NETRB.framework,
 * wifid reads it from the dynamic store, starts or stops the access point, and reports the clients it sees back here.
 *
 * So this service keeps the state and the client counts, publishes them the way misd does (the dynamic store key
 * "com.apple.MobileInternetSharing" and a notification to every NETRB client), and answers misd's requests. It starts
 * off on every boot, and only programs with the entitlement misd asks for are answered.
 *
 * It also passes iOS's Low Power Mode on to iKernel, because it is the one daemon of ours that always runs.
 */
#include <CoreFoundation/CoreFoundation.h>
#include <dispatch/dispatch.h>
#include <notify.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>
#include <xpc/xpc.h>

/* Private, in the libxpc of every iOS. */
extern xpc_object_t xpc_connection_copy_entitlement_value(xpc_connection_t, const char *);

#define SERVICE "com.apple.MobileInternetSharing"
#define ENTITLEMENT "com.apple.MobileInternetSharing.allow"

/* The iOS SDK hides these three; the libraries of every iOS have them. */
#ifndef MISD_TEST
typedef const struct __SCDynamicStore *StoreRef;
extern StoreRef store_create(CFAllocatorRef, CFStringRef, void *, void *) __asm__("_SCDynamicStoreCreate");
extern Boolean store_set(StoreRef, CFStringRef, CFPropertyListRef) __asm__("_SCDynamicStoreSetValue");
extern xpc_connection_t listen_on(const char *, dispatch_queue_t,
                                  uint64_t) __asm__("_xpc_connection_create_mach_service");
#define LISTENER 1
#endif

/* Requests ("xpcKey"), answers ("response"), states and the notification, as NETRB.framework uses them. */
enum {
    CREATE = 1000,
    START_SERVICE,
    STOP_SERVICE,
    GET_STATE,
    SET_STATE,
    GET_PORTS,
    SET_PORTS,
    MORE_HOSTS,
    ADD_HOST,
    REMOVE_HOST,
    GET_HOST_COUNT,
    SET_HOST_COUNT,
    DESTROY,
    GET_EXT_NAME,
};
enum { FAILED = 2000, OK = 2001, DENIED = 2002 };
enum { STATE_OFF = 1022, STATE_ON = 1023 };
enum { CHANGED = 5000 };

/* A host's kind: 2 Ethernet, 3 AirPort, 4 Bluetooth, 5 USB-Ethernet, 6 Wifi-NAN (0 and 1 have no name). */
enum { HOST_KINDS = 7 };
static const char *const kinds[HOST_KINDS] = {NULL, NULL, "Ethernet", "AirPort", "Bluetooth", "USB-Ethernet", "Wifi-NAN"};
/* hostapd's max_num_sta in hotspot.rs. */
static const uint32_t max_hosts = 5;

struct peer {
    struct peer *next;
    xpc_connection_t connection; /* its requests */
    xpc_connection_t notify;     /* the endpoint it gave for our notifications, or NULL */
    char interface[16];          /* the shared interface of its started service, or empty */
};

/* Everything below runs on this one queue. */
static dispatch_queue_t queue;
static struct peer *peers;
static uint64_t state = STATE_OFF;
static uint32_t hosts[HOST_KINDS];
static uint64_t next_client = 1;

static uint32_t host_count(void) {
    uint32_t n = 0;
    for (int i = 0; i < HOST_KINDS; i++) n += hosts[i];
    return n;
}

static void put_number(CFMutableDictionaryRef dict, CFStringRef key, uint64_t value) {
    int32_t v = (int32_t)value;
    CFNumberRef number = CFNumberCreate(NULL, kCFNumberSInt32Type, &v);
    CFDictionarySetValue(dict, key, number);
    CFRelease(number);
}

static CFMutableDictionaryRef new_dict(void) {
    return CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
}

/* The dictionary wifid and SpringBoard watch. */
static CFDictionaryRef copy_status(void) {
    CFMutableDictionaryRef status = new_dict(), all = new_dict(), types = new_dict();
    put_number(status, CFSTR("State"), state);
    put_number(status, CFSTR("Reason"), 0);
    put_number(status, CFSTR("Errnum"), 0);

    CFMutableArrayRef inside = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
    CFMutableArrayRef outside = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
    for (struct peer *p = peers; p; p = p->next) {
        CFStringRef name = p->interface[0] ? CFStringCreateWithCString(NULL, p->interface, kCFStringEncodingASCII) : NULL;
        if (!name) continue;
        CFArrayAppendValue(inside, name);
        CFRelease(name);
    }
    if (CFArrayGetCount(inside)) CFArrayAppendValue(outside, CFSTR("pdp_ip0"));
    CFDictionarySetValue(status, CFSTR("InternalInterfaces"), inside);
    CFDictionarySetValue(status, CFSTR("ExternalInterfaces"), outside);

    for (int i = 0; i < HOST_KINDS; i++) {
        CFStringRef name = kinds[i] ? CFStringCreateWithCString(NULL, kinds[i], kCFStringEncodingASCII) : NULL;
        if (!name) continue;
        put_number(types, name, hosts[i]);
        CFRelease(name);
    }
    put_number(all, CFSTR("Max"), max_hosts);
    put_number(all, CFSTR("Current"), host_count());
    CFDictionarySetValue(all, CFSTR("MoreAllowed"), host_count() < max_hosts ? kCFBooleanTrue : kCFBooleanFalse);
    CFDictionarySetValue(all, CFSTR("Type"), types);
    CFDictionarySetValue(status, CFSTR("Hosts"), all);
    CFRelease(inside);
    CFRelease(outside);
    CFRelease(types);
    CFRelease(all);
    return status;
}

/* The store first: a client that is told to look must find the new state. */
static void publish(void) {
    static StoreRef store;
    if (!store) store = store_create(NULL, CFSTR(SERVICE), NULL, NULL);
    CFDictionaryRef status = copy_status();
    if (!store || !store_set(store, CFSTR(SERVICE), status)) {
        fprintf(stderr, "oneios-misd: the dynamic store refused the state\n");
        /* configd may have restarted: a new session next time. */
        if (store) CFRelease(store);
        store = NULL;
    }
    CFRelease(status);
    for (struct peer *p = peers; p; p = p->next) {
        if (!p->notify) continue;
        xpc_object_t message = xpc_dictionary_create(NULL, NULL, 0);
        xpc_dictionary_set_uint64(message, "notification", CHANGED);
        xpc_connection_send_message(p->notify, message);
        xpc_release(message);
    }
}

static void drop_notify(struct peer *p) {
    if (!p->notify) return;
    xpc_connection_cancel(p->notify);
    xpc_release(p->notify);
    p->notify = NULL;
}

static uint64_t create_client(struct peer *p, xpc_object_t request, xpc_object_t reply) {
    xpc_object_t endpoint = xpc_dictionary_get_value(request, "clientCommunication");
    if (!endpoint || xpc_get_type(endpoint) != XPC_TYPE_ENDPOINT) return FAILED;
    drop_notify(p);
    p->notify = xpc_connection_create_from_endpoint((xpc_endpoint_t)endpoint);
    if (!p->notify) return FAILED;
    xpc_connection_set_target_queue(p->notify, queue);
    /* The client's end closing is seen on its request connection too. */
    xpc_connection_set_event_handler(p->notify, ^(xpc_object_t event) { (void)event; });
    xpc_connection_resume(p->notify);
    char name[32];
    snprintf(name, sizeof name, "oneios-%llu", (unsigned long long)next_client++);
    xpc_dictionary_set_string(reply, "clientid", name);
    return OK;
}

static uint64_t start_service(struct peer *p, xpc_object_t request) {
    xpc_object_t param = xpc_dictionary_get_value(request, "interfaceParam");
    const char *name = NULL;
    if (param && xpc_get_type(param) == XPC_TYPE_DICTIONARY) name = xpc_dictionary_get_string(param, "interfaceName");
    if (!name || !*name || strlen(name) >= sizeof p->interface) return FAILED;
    strlcpy(p->interface, name, sizeof p->interface);
    fprintf(stderr, "oneios-misd: sharing over %s\n", p->interface);
    publish();
    return OK;
}

static uint64_t set_state(uint64_t wanted) {
    if (wanted != STATE_ON && wanted != STATE_OFF) return FAILED;
    if (wanted == state) return OK;
    state = wanted;
    if (state == STATE_OFF) memset(hosts, 0, sizeof hosts);
    fprintf(stderr, "oneios-misd: Personal Hotspot %s\n", state == STATE_ON ? "on" : "off");
    publish();
    return OK;
}

static uint64_t change_hosts(uint64_t kind, int64_t count) {
    if (kind == 0 || kind >= HOST_KINDS || count < 0 || count > UINT8_MAX) return FAILED;
    if (count > hosts[kind] && host_count() - hosts[kind] + count > max_hosts) return FAILED;
    if (hosts[kind] != count) {
        hosts[kind] = (uint32_t)count;
        publish();
    }
    return OK;
}

/* Answers one request of a client that may ask. */
static uint64_t answer(struct peer *p, xpc_object_t request, xpc_object_t reply) {
    uint64_t kind = xpc_dictionary_get_uint64(request, "hostType");
    int64_t now = kind < HOST_KINDS ? hosts[kind] : 0;
    switch (xpc_dictionary_get_uint64(request, "xpcKey")) {
    case CREATE:
        return create_client(p, request, reply);
    case START_SERVICE:
        return start_service(p, request);
    case STOP_SERVICE:
        if (!p->interface[0]) return FAILED;
        p->interface[0] = 0;
        publish();
        return OK;
    case GET_STATE:
        xpc_dictionary_set_uint64(reply, "state", state);
        xpc_dictionary_set_uint64(reply, "reason", 0);
        return OK;
    case SET_STATE:
        return set_state(xpc_dictionary_get_uint64(request, "state"));
    case MORE_HOSTS:
        return host_count() < max_hosts ? OK : FAILED;
    case ADD_HOST:
        return change_hosts(kind, now + 1);
    case REMOVE_HOST:
        return change_hosts(kind, now - 1);
    case GET_HOST_COUNT:
        xpc_dictionary_set_uint64(reply, "maxHosts", max_hosts);
        xpc_dictionary_set_uint64(reply, "currentHosts", host_count());
        return OK;
    case SET_HOST_COUNT: {
        uint64_t count = xpc_dictionary_get_uint64(request, "hosts");
        return count > UINT8_MAX ? FAILED : change_hosts(kind, (int64_t)count);
    }
    case DESTROY:
        drop_notify(p);
        return OK;
    case GET_EXT_NAME:
        xpc_dictionary_set_string(reply, "extName", "pdp_ip0");
        return OK;
    default: /* port forwarding and virtual machine networks */
        return FAILED;
    }
}

static bool allowed(xpc_connection_t connection) {
    xpc_object_t value = xpc_connection_copy_entitlement_value(connection, ENTITLEMENT);
    bool ok = value && xpc_get_type(value) == XPC_TYPE_BOOL && xpc_bool_get_value(value);
    if (value) xpc_release(value);
    return ok;
}

static void forget(struct peer *p) {
    for (struct peer **at = &peers; *at; at = &(*at)->next) {
        if (*at != p) continue;
        *at = p->next;
        bool shared = p->interface[0];
        drop_notify(p);
        xpc_release(p->connection);
        free(p);
        if (shared) publish();
        return;
    }
}

static void serve(xpc_connection_t connection, bool may_ask) {
    struct peer *p = calloc(1, sizeof *p);
    if (!p) abort();
    p->connection = (xpc_connection_t)xpc_retain(connection);
    p->next = peers;
    peers = p;
    xpc_connection_set_target_queue(connection, queue);
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) {
        if (xpc_get_type(event) == XPC_TYPE_ERROR) {
            if (event == XPC_ERROR_CONNECTION_INVALID) forget(p);
            return;
        }
        xpc_object_t reply = xpc_get_type(event) == XPC_TYPE_DICTIONARY ? xpc_dictionary_create_reply(event) : NULL;
        if (!reply) return;
        xpc_dictionary_set_uint64(reply, "response", may_ask ? answer(p, event, reply) : DENIED);
        xpc_connection_send_message(p->connection, reply);
        xpc_release(reply);
    });
    xpc_connection_resume(connection);
}

/* iOS's Low Power Mode, for the phone. powerd keeps it as the state of a public notification (what
 * NSProcessInfo.lowPowerModeEnabled reads) and posts that on a change. iKernel passes the number to the Android side,
 * which then lowers the refresh rate and the clocks (docs/native-runtime.md, "Low Power Mode"). Nothing is polled, and
 * an iKernel without the sysctl only ignores it. */
#ifndef LOW_POWER_KEY
#define LOW_POWER_KEY "com.apple.system.lowpowermode"
#endif
#define LOW_POWER_SYSCTL "kern.oneios_low_power"
static int low_power_told = -1;

static void tell_low_power(int token) {
    uint64_t state = 0;
    if (notify_get_state(token, &state) != NOTIFY_STATUS_OK) return;
    int on = state != 0;
    if (on == low_power_told) return;
    if (sysctlbyname(LOW_POWER_SYSCTL, NULL, NULL, &on, sizeof on) != 0) return;
    low_power_told = on;
    fprintf(stderr, "oneios-misd: Low Power Mode %s\n", on ? "on" : "off");
}

static void watch_low_power(void) {
    int token;
    if (notify_register_dispatch(LOW_POWER_KEY, &token, queue, ^(int t) { tell_low_power(t); }) != NOTIFY_STATUS_OK) {
        fprintf(stderr, "oneios-misd: no Low Power Mode notification\n");
        return;
    }
    /* The state as it is: the mode can be on from before this start. */
    dispatch_async(queue, ^{ tell_low_power(token); });
}

#ifndef MISD_TEST
int main(void) {
    queue = dispatch_queue_create("org.oneios.misd", DISPATCH_QUEUE_SERIAL);
    xpc_connection_t listener = listen_on(SERVICE, queue, LISTENER);
    xpc_connection_set_event_handler(listener, ^(xpc_object_t event) {
        if (xpc_get_type(event) == XPC_TYPE_CONNECTION) {
            serve((xpc_connection_t)event, allowed((xpc_connection_t)event));
        } else if (event == XPC_ERROR_CONNECTION_INVALID) {
            fprintf(stderr, "oneios-misd: cannot listen on " SERVICE "\n");
            exit(1);
        }
    });
    dispatch_async(queue, ^{ publish(); });
    watch_low_power();
    xpc_connection_resume(listener);
    fprintf(stderr, "oneios-misd: listening on " SERVICE ", Personal Hotspot off\n");
    dispatch_main();
}
#endif
