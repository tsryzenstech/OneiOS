/* SPDX-License-Identifier: MIT */
#undef NDEBUG
#include "headset_logic.h"

#include <assert.h>
#include <math.h>
#include <stdio.h>

int main(void)
{
    static const uint8_t bytes[6] = { 0x02, 0x00, 0x5e, 0x10, 0xab, 0xcd };
    headset_address address = { { 0 } };
    assert(headset_address_parse("02:00:5E:10:ab:CD", &address));
    assert(headset_address_matches(&address, bytes, 6));
    assert(!headset_address_matches(&address, bytes, 5));
    assert(!headset_address_matches(&address, NULL, 6));
    assert(headset_address_parse("02-00-5e-10-ab-cd-tacl", &address));
    assert(headset_address_matches(&address, bytes, 6));
    static const char *const bad[] = { "", "0", "02:00:5e:10:ab", "02:00:5e:10:ab:c", "02:00:5e:10:ab:cdx",
        "02:00:5e:10:ab:cd:01", "02005e10abcd", "00:00:00:00:00:00", "ff:ff:ff:ff:ff:ff", "Speaker", NULL };
    for (int i = 0; bad[i]; i++)
        assert(!headset_address_parse(bad[i], &address));
    assert(!headset_address_parse(NULL, &address));
    assert(headset_address_matches(&address, bytes, 6)); /* a refused text leaves the old value */

    assert(headset_is_apple_model(HEADSET_MAX_MODEL));
    assert(headset_is_apple_model("Device1,8223"));
    assert(!headset_is_apple_model("Device1,10"));
    assert(!headset_is_apple_model("Device1494,8202"));
    assert(!headset_is_apple_model("Device1,8202x"));
    assert(!headset_is_apple_model(NULL));

    /* As shipped: nothing is known, nothing is offered, and a set fails. */
    const headset_command *command = &(headset_command) { 0 };
    assert(!headset_protocols[0]);
    assert(!headset_protocol_find(headset_protocols, 0x05d6, 0x000a));
    assert(!headset_protocol_modes(NULL));
    assert(headset_protocol_encode(NULL, HEADSET_MODE_ANC, &command) == HEADSET_NO_PROTOCOL && !command);

    /* The mapping itself, with made-up bytes for a made-up headset. */
    static const headset_command commands[] = {
        { HEADSET_MODE_OFF, 1, { 0xaa } }, { HEADSET_MODE_ANC, 2, { 0xbb, 0xcc } }, { HEADSET_MODE_TRANSPARENCY, 0, { 0 } }
    };
    static const headset_protocol fake = { 0xffff, 1, HEADSET_TRANSPORT_RFCOMM, { 0 }, commands, 3 };
    static const headset_protocol single = { 0xffff, 2, HEADSET_TRANSPORT_GATT, { 0 }, commands, 1 };
    static const headset_protocol *const table[] = { &fake, &single, NULL };
    assert(headset_protocol_find(table, 0xffff, 1) == &fake);
    assert(!headset_protocol_find(table, 0xffff, 3));
    assert(headset_protocol_modes(&fake) == (HEADSET_MODE_OFF | HEADSET_MODE_ANC));
    assert(!headset_protocol_modes(&single));
    assert(headset_protocol_encode(&fake, HEADSET_MODE_ANC, &command) == HEADSET_OK && command == &commands[1]);
    assert(headset_protocol_encode(&fake, HEADSET_MODE_TRANSPARENCY, &command) == HEADSET_BAD_COMMAND && !command);
    assert(headset_protocol_encode(&fake, 8, &command) == HEADSET_NO_SUCH_MODE);

    assert(headset_cap(NAN) == HEADSET_DEFAULT_CAP);
    assert(headset_cap(0) == HEADSET_DEFAULT_CAP);
    assert(headset_cap(0.1) == 0.25f);
    assert(headset_cap(2) == 1.0f);
    assert(headset_cap(0.5) == 0.5f);
    assert(headset_over_cap(1.0f, HEADSET_DEFAULT_CAP));
    assert(!headset_over_cap(80.0f / 127.0f, HEADSET_DEFAULT_CAP)); /* AVRCP's rounding must not cause a loop */
    assert(!headset_over_cap(HEADSET_DEFAULT_CAP, HEADSET_DEFAULT_CAP));
    assert(!headset_over_cap(NAN, HEADSET_DEFAULT_CAP));
    assert(!headset_over_cap(1.0f, 1.0f));

    headset_link link = { 0 };
    headset_link_restart(&link, 100);
    assert(!headset_link_up(&link, 101)); /* was already connected */
    assert(!headset_link_up(&link, 200)); /* a property update, not a connection */
    headset_link_down(&link);
    assert(headset_link_up(&link, 201));
    assert(!headset_link_up(&link, 202));
    headset_link_restart(&link, 300); /* bluetoothd restarted */
    assert(!headset_link_up(&link, 301));
    puts("headset: ok");
    return 0;
}
