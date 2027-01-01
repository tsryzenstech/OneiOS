/* SPDX-License-Identifier: MIT */
#ifndef ONEIOS_HEADSET_LOGIC_H
#define ONEIOS_HEADSET_LOGIC_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* AirPods Max (Lightning): the model string iOS gives it and the banner art it has on disk. */
#define HEADSET_MAX_PRODUCT 8202u
#define HEADSET_MAX_MODEL "Device1,8202"

/* 10 of iOS's 16 volume steps. Chosen by hand, not measured. */
#define HEADSET_DEFAULT_CAP 0.625f

typedef struct { uint8_t bytes[6]; } headset_address;

/* "AA:BB:CC:DD:EE:FF" or with '-', alone or followed by a route suffix ("-tacl"). */
bool headset_address_parse(const char *text, headset_address *out);
bool headset_address_matches(const headset_address *address, const void *bytes, size_t length);

/* True for the model string of a real Apple or Beats headset ("Device1," and a product in 0x2000-0x20ff). */
bool headset_is_apple_model(const char *model);

/* The bits iOS uses for a listening mode (MRUListeningModeController). */
enum {
    HEADSET_MODE_OFF = 1,
    HEADSET_MODE_ANC = 2,
    HEADSET_MODE_TRANSPARENCY = 4,
};

/*
 * The control protocol of Picun's headsets, read from the frames that Picun's own Android app builds (README.md).
 * A frame is FC FA, the length of the data, a command, the data, and a CRC-8/MAXIM over all of that. Without data it
 * asks for the value. Only the commands below can be built here: the same channel also resets the headset.
 */
#define HEADSET_FRAME_MAX 8
enum {
    HEADSET_COMMAND_BATTERY = 0x74, /* only asked. left there, left %, right there, right %; 0 and 255 are no value */
    HEADSET_COMMAND_NOISE = 0x76, /* mode, scene, level; modes 0 off, 1 noise cancelling, 2 transparency */
    HEADSET_COMMAND_LEAK = 0x90,  /* 0 off (bass), 1 leak proof, 2 vocal */
};
enum { HEADSET_LEAK_ON = 1 };

typedef struct {
    const char *name;
    uint16_t vendor, product; /* of the chip maker, shared by many headsets: only a reason to look for the service */
    const char *service, *notify, *write;
} headset_protocol;

/* NULL-terminated. */
extern const headset_protocol *const headset_protocols[];
const headset_protocol *headset_protocol_find(unsigned vendor, unsigned product);
const headset_protocol *headset_protocol_named(const char *name);
/* True for the name a Picun headset leaves the factory with. The owner may have given it another one. */
bool headset_name_is_picun(const char *name);

/* Seconds to wait after the nth failure in a row, 0 to stop until the headset connects again. A headset that only has
 * the chip maker's numbers, and may be of another brand, gets one more try; a chosen one gets five. */
unsigned headset_retry_delay(unsigned failures, bool chosen);

/* Each returns the length of the frame, 0 when there is none to send. */
size_t headset_frame_query(uint8_t out[HEADSET_FRAME_MAX], uint8_t command);
size_t headset_frame_noise(uint8_t out[HEADSET_FRAME_MAX], unsigned mode);
size_t headset_frame_leak_on(uint8_t out[HEADSET_FRAME_MAX]);

/* The command and first value of a reply or notification. False for anything else, or for one without a value. */
bool headset_frame_read(const void *bytes, size_t length, uint8_t *command, uint8_t *value);
/* The charge in percent of a 0x74 reply, the lower one of two sides; -1 when it has none. */
int headset_battery_read(const void *bytes, size_t length);
/* The HEADSET_MODE_ bit for the value of a 0x76 reply; 0 for a value that is not known. */
unsigned headset_noise_mode(uint8_t value);

/* The headset advertises over LE from another address; its manufacturer data has the Bluetooth address iOS shows. */
typedef enum {
    HEADSET_ADVERT_OTHER,
    HEADSET_ADVERT_MINE,
    HEADSET_ADVERT_UNSUPPORTED, /* the chosen headset, of Picun's other family: other frames, no leak-proof command */
} headset_advert;
/* number: Picun's model number as four hexadecimal digits, or 0 when it is not where the app looks for it. */
headset_advert headset_advert_read(const headset_address *address, const void *bytes, size_t length,
    unsigned *number);
bool headset_has_leak_proof(unsigned number);

/* Keeps leak proof on. Each report that it is not leads to at most one frame, later and later if it does not last. */
typedef struct {
    bool sent;
    unsigned failures;
    double last_send, backoff;
} headset_leak;
typedef enum {
    HEADSET_LEAK_FINE,
    HEADSET_LEAK_WAIT,    /* a frame is on its way: its answer decides */
    HEADSET_LEAK_SEND,    /* switch it on after *delay seconds, then ask */
    HEADSET_LEAK_GIVE_UP, /* refused twice: wait for the next report, at least a minute from now */
} headset_leak_step;
headset_leak_step headset_leak_report(headset_leak *leak, uint8_t value, double now, double *delay);

/* What audioaccessoryd tells SpringBoard, as the state of a Darwin notification. 0: no control channel. */
uint64_t headset_state_pack(unsigned mode);
/* False when there is no control channel, and for a state that was not packed here. */
bool headset_state_read(uint64_t state, unsigned *mode);
/* What SpringBoard asks for. The count makes two equal requests differ. */
uint64_t headset_request_pack(unsigned mode, uint32_t count);
unsigned headset_request_read(uint64_t request);

/* A cap from the settings: the default when it is not a number, else kept in 0.25-1. */
float headset_cap(double wanted);
bool headset_over_cap(float volume, float cap);

/* One banner per connection. Links already up when watching starts, or restarts, stay quiet. */
typedef struct {
    bool connected;
    double quiet_until;
} headset_link;
void headset_link_restart(headset_link *link, double now);
bool headset_link_up(headset_link *link, double now);
void headset_link_down(headset_link *link);

#endif
