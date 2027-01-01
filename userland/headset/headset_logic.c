/* SPDX-License-Identifier: MIT */
#include "headset_logic.h"

#include <math.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

#define QUIET_SECONDS 4.0

#define LEAK_ANSWER_SECONDS 0.9 /* less than headset.m waits before it asks */
#define LEAK_QUIET_SECONDS 60.0
#define LEAK_BACKOFF_FIRST 5.0
#define LEAK_BACKOFF_MAX 300.0

static int nibble(char c)
{
    if (c >= '0' && c <= '9')
        return c - '0';
    if (c >= 'a' && c <= 'f')
        return c - 'a' + 10;
    if (c >= 'A' && c <= 'F')
        return c - 'A' + 10;
    return -1;
}

bool headset_address_parse(const char *text, headset_address *out)
{
    headset_address parsed;
    unsigned any = 0, all = 0xff;
    if (!text)
        return false;
    for (int i = 0; i < 6; i++) {
        int high = nibble(text[0]);
        int low = high < 0 ? -1 : nibble(text[1]);
        if (low < 0)
            return false;
        parsed.bytes[i] = (uint8_t)(high << 4 | low);
        any |= parsed.bytes[i];
        all &= parsed.bytes[i];
        text += 2;
        if (i < 5) {
            if (*text != ':' && *text != '-')
                return false;
            text++;
        }
    }
    if ((*text && *text != '-') || !any || all == 0xff)
        return false;
    *out = parsed;
    return true;
}

bool headset_address_matches(const headset_address *address, const void *bytes, size_t length)
{
    return bytes && length == sizeof(address->bytes) && !memcmp(address->bytes, bytes, length);
}

bool headset_is_apple_model(const char *model)
{
    static const char prefix[] = "Device1,";
    if (!model || strncmp(model, prefix, sizeof(prefix) - 1))
        return false;
    char *end;
    unsigned long product = strtoul(model + sizeof(prefix) - 1, &end, 10);
    return !*end && product >= 0x2000 && product <= 0x20ff;
}

static const headset_protocol picun = {
    .name = "picun",
    .vendor = 0x05d6, /* Zhuhai Jieli, the chip maker */
    .product = 0x000a,
    .service = "0000ECD0-22ED-CCDB-79C7-71482B33C801",
    .notify = "0000ECD1-22ED-CCDB-79C7-71482B33C801",
    .write = "0000ECD2-22ED-CCDB-79C7-71482B33C801",
};
const headset_protocol *const headset_protocols[] = { &picun, NULL };

const headset_protocol *headset_protocol_find(unsigned vendor, unsigned product)
{
    for (const headset_protocol *const *one = headset_protocols; *one; one++) {
        if ((*one)->vendor == vendor && (*one)->product == product)
            return *one;
    }
    return NULL;
}

const headset_protocol *headset_protocol_named(const char *name)
{
    for (const headset_protocol *const *one = headset_protocols; name && *one; one++) {
        if (!strcmp((*one)->name, name))
            return *one;
    }
    return NULL;
}

bool headset_name_is_picun(const char *name)
{
    /* A word of its own, at the start: "PICUN F8". */
    return name && !strncasecmp(name, "picun", 5) && (!name[5] || name[5] == ' ' || name[5] == '-' || name[5] == '_');
}

unsigned headset_retry_delay(unsigned failures, bool chosen)
{
    static const unsigned seconds[] = { 5, 15, 45, 120, 300 };
    size_t count = chosen ? sizeof(seconds) / sizeof(*seconds) : 1;
    return failures && failures <= count ? seconds[failures - 1] : 0;
}

static uint8_t crc8(const uint8_t *bytes, size_t length)
{
    uint8_t crc = 0;
    while (length--) {
        crc ^= *bytes++;
        for (int i = 0; i < 8; i++)
            crc = (uint8_t)(crc & 1 ? crc >> 1 ^ 0x8c : crc >> 1);
    }
    return crc;
}

static size_t frame(uint8_t out[HEADSET_FRAME_MAX], uint8_t command, const uint8_t *data, size_t count)
{
    bool known = command == HEADSET_COMMAND_NOISE || command == HEADSET_COMMAND_LEAK
        || (command == HEADSET_COMMAND_BATTERY && !count);
    if (!known || count + 5 > HEADSET_FRAME_MAX)
        return 0;
    out[0] = 0xfc;
    out[1] = 0xfa;
    out[2] = (uint8_t)count;
    out[3] = command;
    if (count)
        memcpy(out + 4, data, count);
    out[4 + count] = crc8(out, 4 + count);
    return count + 5;
}

size_t headset_frame_query(uint8_t out[HEADSET_FRAME_MAX], uint8_t command)
{
    return frame(out, command, NULL, 0);
}

size_t headset_frame_noise(uint8_t out[HEADSET_FRAME_MAX], unsigned mode)
{
    /* No scene and no level, as the buttons on the app's first page send it: the headset uses its own. */
    uint8_t data[3] = { 0 };
    if (mode == HEADSET_MODE_ANC)
        data[0] = 1;
    else if (mode == HEADSET_MODE_TRANSPARENCY)
        data[0] = 2;
    else if (mode != HEADSET_MODE_OFF)
        return 0;
    return frame(out, HEADSET_COMMAND_NOISE, data, sizeof(data));
}

size_t headset_frame_leak_on(uint8_t out[HEADSET_FRAME_MAX])
{
    static const uint8_t on = HEADSET_LEAK_ON;
    return frame(out, HEADSET_COMMAND_LEAK, &on, 1);
}

/* The app reads the length and the command at these places and checks neither the first two bytes nor the CRC. */
bool headset_frame_read(const void *bytes, size_t length, uint8_t *command, uint8_t *value)
{
    const uint8_t *b = bytes;
    if (!b || length < 5 || !b[2] || length < 4u + b[2])
        return false;
    *command = b[3];
    *value = b[4];
    return true;
}

int headset_battery_read(const void *bytes, size_t length)
{
    const uint8_t *b = bytes;
    int lowest = -1;
    if (!b || length < 5 || b[3] != HEADSET_COMMAND_BATTERY || length < 4u + b[2])
        return -1;
    for (unsigned side = 0; side + 2u <= b[2] && side < 4; side += 2) {
        int percent = b[4 + side] ? b[5 + side] : 0;
        if (percent >= 1 && percent <= 100 && (lowest < 0 || percent < lowest))
            lowest = percent;
    }
    return lowest;
}

unsigned headset_noise_mode(uint8_t value)
{
    static const unsigned modes[] = { HEADSET_MODE_OFF, HEADSET_MODE_ANC, HEADSET_MODE_TRANSPARENCY };
    return value < sizeof(modes) / sizeof(*modes) ? modes[value] : 0;
}

headset_advert headset_advert_read(const headset_address *address, const void *bytes, size_t length,
    unsigned *number)
{
    static const uint8_t plain[] = { 0xff, 0xff, 0xff, 0xff }, other[] = { 'C', 'X', 'W' };
    const uint8_t *b = bytes;
    *number = 0;
    if (!b || length < 10)
        return HEADSET_ADVERT_OTHER;
    bool known = !memcmp(b, plain, sizeof(plain));
    if (!known && memcmp(b, other, sizeof(other)))
        return HEADSET_ADVERT_OTHER;
    for (size_t at = known ? sizeof(plain) : sizeof(other); at + 6 <= length; at++) {
        bool forward = true, backward = true;
        for (size_t i = 0; i < 6; i++) {
            forward &= b[at + i] == address->bytes[i];
            backward &= b[at + i] == address->bytes[5 - i];
        }
        if (!forward && !backward)
            continue;
        if (!known)
            return HEADSET_ADVERT_UNSUPPORTED;
        /* Two layouts: the number at 6 and the address at 16, or the address last and the number 16 from the end. */
        if (forward && at == 16)
            *number = (unsigned)(b[6] << 8 | b[7]);
        else if (backward && at + 6 == length && length >= 20)
            *number = (unsigned)(b[length - 16] << 8 | b[length - 15]);
        return HEADSET_ADVERT_MINE;
    }
    return HEADSET_ADVERT_OTHER;
}

bool headset_has_leak_proof(unsigned number)
{
    return number != 0x0053; /* the one model the app never asks */
}

headset_leak_step headset_leak_report(headset_leak *leak, uint8_t value, double now, double *delay)
{
    *delay = 0;
    if (value == HEADSET_LEAK_ON) {
        leak->failures = 0;
        return HEADSET_LEAK_FINE;
    }
    if (leak->sent && now < leak->last_send + LEAK_ANSWER_SECONDS)
        return HEADSET_LEAK_WAIT;
    if (!leak->sent || now - leak->last_send >= LEAK_QUIET_SECONDS + leak->backoff) {
        leak->failures = 0;
        leak->backoff = 0;
    } else {
        if (leak->failures >= 2)
            return HEADSET_LEAK_GIVE_UP;
        leak->backoff = leak->backoff > 0 ? fmin(leak->backoff * 2, LEAK_BACKOFF_MAX) : LEAK_BACKOFF_FIRST;
        *delay = leak->backoff;
    }
    leak->sent = true;
    leak->failures++;
    leak->last_send = now + *delay;
    return HEADSET_LEAK_SEND;
}

/* "OH" above the mode, so that a state left by something else is not taken for ours. */
#define STATE_MARK ((uint64_t)0x4f48 << 16)

uint64_t headset_state_pack(unsigned mode)
{
    return STATE_MARK | mode;
}

bool headset_state_read(uint64_t state, unsigned *mode)
{
    *mode = (unsigned)(state & 7);
    return (state & ~(uint64_t)7) == STATE_MARK;
}

uint64_t headset_request_pack(unsigned mode, uint32_t count)
{
    return (uint64_t)count << 32 | mode;
}

unsigned headset_request_read(uint64_t request)
{
    return (unsigned)(request & 7);
}

float headset_cap(double wanted)
{
    if (!isfinite(wanted) || wanted <= 0)
        return HEADSET_DEFAULT_CAP;
    return (float)fmin(fmax(wanted, 0.25), 1.0);
}

bool headset_over_cap(float volume, float cap)
{
    /* AVRCP rounds to 1/127, so the headset can answer slightly above what was set. */
    return isfinite(volume) && volume > cap + 0.02f;
}

void headset_link_restart(headset_link *link, double now)
{
    link->connected = false;
    link->quiet_until = now + QUIET_SECONDS;
}

bool headset_link_up(headset_link *link, double now)
{
    bool first = !link->connected;
    link->connected = true;
    return first && now >= link->quiet_until;
}

void headset_link_down(headset_link *link)
{
    link->connected = false;
}
