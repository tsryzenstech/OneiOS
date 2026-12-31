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

typedef enum {
    HEADSET_TRANSPORT_RFCOMM = 1,
    HEADSET_TRANSPORT_GATT,
} headset_transport;

#define HEADSET_COMMAND_MAX 32
typedef struct {
    unsigned mode;
    uint8_t length;
    uint8_t bytes[HEADSET_COMMAND_MAX];
} headset_command;

/* What one headset model answers to. An entry needs a capture of the maker's own app (README.md). */
typedef struct {
    uint16_t vendor, product;
    headset_transport transport;
    uint8_t service[16];
    const headset_command *commands;
    size_t count;
} headset_protocol;

typedef enum {
    HEADSET_OK,
    HEADSET_NO_PROTOCOL,
    HEADSET_NO_SUCH_MODE,
    HEADSET_BAD_COMMAND,
} headset_result;

/* NULL-terminated. Empty: no Picun or other headset's commands are known. */
extern const headset_protocol *const headset_protocols[];

const headset_protocol *headset_protocol_find(const headset_protocol *const *table, unsigned vendor,
    unsigned product);
/* The modes the headset really has; 0 (offer nothing) unless there are at least two to choose from. */
unsigned headset_protocol_modes(const headset_protocol *protocol);
headset_result headset_protocol_encode(const headset_protocol *protocol, unsigned mode,
    const headset_command **command);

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
