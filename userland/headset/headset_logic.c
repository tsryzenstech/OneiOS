/* SPDX-License-Identifier: MIT */
#include "headset_logic.h"

#include <math.h>
#include <stdlib.h>
#include <string.h>

#define QUIET_SECONDS 4.0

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

const headset_protocol *const headset_protocols[] = { NULL };

const headset_protocol *headset_protocol_find(const headset_protocol *const *table, unsigned vendor,
    unsigned product)
{
    for (; *table; table++) {
        if ((*table)->vendor == vendor && (*table)->product == product)
            return *table;
    }
    return NULL;
}

static bool one_mode(unsigned mode)
{
    return mode == HEADSET_MODE_OFF || mode == HEADSET_MODE_ANC || mode == HEADSET_MODE_TRANSPARENCY;
}

static bool usable(const headset_command *command)
{
    return one_mode(command->mode) && command->length && command->length <= HEADSET_COMMAND_MAX;
}

unsigned headset_protocol_modes(const headset_protocol *protocol)
{
    unsigned modes = 0;
    for (size_t i = 0; protocol && i < protocol->count; i++) {
        if (usable(&protocol->commands[i]))
            modes |= protocol->commands[i].mode;
    }
    return modes & (modes - 1) ? modes : 0;
}

headset_result headset_protocol_encode(const headset_protocol *protocol, unsigned mode,
    const headset_command **command)
{
    *command = NULL;
    if (!protocol)
        return HEADSET_NO_PROTOCOL;
    for (size_t i = 0; i < protocol->count; i++) {
        if (protocol->commands[i].mode != mode)
            continue;
        if (!usable(&protocol->commands[i]))
            return HEADSET_BAD_COMMAND;
        *command = &protocol->commands[i];
        return HEADSET_OK;
    }
    return HEADSET_NO_SUCH_MODE;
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
