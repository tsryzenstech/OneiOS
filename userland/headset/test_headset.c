/* SPDX-License-Identifier: MIT */
#undef NDEBUG
#include "headset_logic.h"

#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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

    const headset_protocol *picun = headset_protocol_find(0x05d6, 0x000a);
    assert(picun && picun == headset_protocols[0] && !headset_protocols[1]);
    assert(!headset_protocol_find(0x05d6, 0x000b) && !headset_protocol_find(0, 0));
    assert(!headset_protocol_find(0x004c, 0x200a)); /* real AirPods Max: never ours */
    assert(headset_protocol_named("picun") == picun && !headset_protocol_named("x") && !headset_protocol_named(NULL));
    assert(headset_name_is_picun("PICUN F8") && headset_name_is_picun("Picun") && headset_name_is_picun("picun-B8"));
    assert(!headset_name_is_picun("Picunia") && !headset_name_is_picun("My Picun") && !headset_name_is_picun(NULL));
    assert(!headset_retry_delay(0, true) && headset_retry_delay(1, true) == 5 && headset_retry_delay(5, true) == 300);
    assert(!headset_retry_delay(6, true) && headset_retry_delay(1, false) == 5 && !headset_retry_delay(2, false));

    /* Frames as the maker's app builds them; the last byte was made with the app's own CRC table. */
    uint8_t frame[HEADSET_FRAME_MAX];
#define SAME(length, ...) \
    do { \
        static const uint8_t wanted[] = { __VA_ARGS__ }; \
        assert((length) == sizeof(wanted) && !memcmp(frame, wanted, sizeof(wanted))); \
    } while (0)
    SAME(headset_frame_query(frame, HEADSET_COMMAND_NOISE), 0xfc, 0xfa, 0x00, 0x76, 0xa1);
    SAME(headset_frame_query(frame, HEADSET_COMMAND_LEAK), 0xfc, 0xfa, 0x00, 0x90, 0x95);
    SAME(headset_frame_noise(frame, HEADSET_MODE_OFF), 0xfc, 0xfa, 0x03, 0x76, 0x00, 0x00, 0x00, 0x13);
    SAME(headset_frame_noise(frame, HEADSET_MODE_ANC), 0xfc, 0xfa, 0x03, 0x76, 0x01, 0x00, 0x00, 0xb8);
    SAME(headset_frame_noise(frame, HEADSET_MODE_TRANSPARENCY), 0xfc, 0xfa, 0x03, 0x76, 0x02, 0x00, 0x00, 0x5c);
    SAME(headset_frame_leak_on(frame), 0xfc, 0xfa, 0x01, 0x90, 0x01, 0xdb);
    SAME(headset_frame_query(frame, HEADSET_COMMAND_BATTERY), 0xfc, 0xfa, 0x00, 0x74, 0x1d);
    /* No other command, among them the factory reset (0x70), can be built. */
    for (unsigned command = 0; command < 256; command++) {
        bool ours = command == HEADSET_COMMAND_NOISE || command == HEADSET_COMMAND_LEAK
            || command == HEADSET_COMMAND_BATTERY;
        assert((headset_frame_query(frame, (uint8_t)command) != 0) == ours);
    }
    assert(!headset_frame_noise(frame, 0) && !headset_frame_noise(frame, 3) && !headset_frame_noise(frame, 8));

    uint8_t command = 0, value = 0;
    static const uint8_t reply[] = { 0xfc, 0xfa, 0x03, 0x76, 0x01, 0x04, 0x10, 0x1e };
    assert(headset_frame_read(reply, sizeof(reply), &command, &value));
    assert(command == HEADSET_COMMAND_NOISE && value == 1);
    assert(headset_frame_read(reply, 7, &command, &value)); /* the app does not need the CRC */
    assert(!headset_frame_read(reply, 6, &command, &value));
    assert(!headset_frame_read(reply, 0, &command, &value) && !headset_frame_read(NULL, 8, &command, &value));
    static const uint8_t empty[] = { 0xfc, 0xfa, 0x00, 0x90, 0x95 };
    assert(!headset_frame_read(empty, sizeof(empty), &command, &value));
    assert(headset_noise_mode(0) == HEADSET_MODE_OFF && headset_noise_mode(1) == HEADSET_MODE_ANC);
    assert(headset_noise_mode(2) == HEADSET_MODE_TRANSPARENCY && !headset_noise_mode(3) && !headset_noise_mode(255));

    /* Battery, as the app reads it: whether a side is there, then its charge. */
#define PACKET(...) ((const uint8_t[]) { 0xfc, 0xfa, __VA_ARGS__ })
#define BATTERY(...) headset_battery_read(PACKET(__VA_ARGS__), sizeof(PACKET(__VA_ARGS__)))
    assert(BATTERY(4, 0x74, 1, 80, 0, 0, 0) == 80 && BATTERY(4, 0x74, 0, 0, 1, 55, 0) == 55);
    assert(BATTERY(4, 0x74, 1, 80, 1, 70, 0) == 70 && BATTERY(2, 0x74, 1, 100, 0) == 100);
    assert(BATTERY(4, 0x74, 1, 255, 1, 0, 0) == -1 && BATTERY(4, 0x74, 0, 80, 0, 80, 0) == -1);
    assert(BATTERY(4, 0x74, 1, 80) == -1 && BATTERY(1, 0x74, 1, 80) == -1 && BATTERY(0, 0x74, 0) == -1); /* cut short */
    assert(BATTERY(4, 0x76, 1, 80, 1, 80, 0) == -1 && headset_battery_read(NULL, 9) == -1);
    /* No packet, however broken, is read past its end or gives a value out of range. */
    uint32_t seed = 1;
    for (int i = 0; i < 200000; i++) {
        uint8_t junk[12];
        for (size_t j = 0; j < sizeof(junk); j++)
            junk[j] = (uint8_t)((seed = seed * 1103515245u + 12345u) >> 16);
        if (i & 1)
            junk[3] = HEADSET_COMMAND_BATTERY;
        size_t length = seed % (sizeof(junk) + 1);
        uint8_t *exact = malloc(length ? length : 1);
        assert(exact);
        memcpy(exact, junk, length);
        int percent = headset_battery_read(exact, length);
        assert(percent == -1 || (percent >= 1 && percent <= 100));
        headset_frame_read(exact, length, &command, &value);
        unsigned ignored;
        assert(headset_advert_read(&address, exact, length, &ignored) == HEADSET_ADVERT_OTHER);
        free(exact);
    }

    /* Advertisements in the layouts the app reads. The address is 02:00:5E:10:AB:CD. */
    unsigned number;
    uint8_t forward[22] = { 0xff, 0xff, 0xff, 0xff, 0x00, 0x02, 0x00, 0x53 };
    memcpy(forward + 16, bytes, 6);
    assert(headset_advert_read(&address, forward, sizeof(forward), &number) == HEADSET_ADVERT_MINE && number == 0x53);
    assert(!headset_has_leak_proof(number) && headset_has_leak_proof(0x0061) && headset_has_leak_proof(0));
    uint8_t backward[24] = { 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x02, 0x00, 0x61 };
    for (int i = 0; i < 6; i++)
        backward[18 + i] = bytes[5 - i];
    assert(headset_advert_read(&address, backward, sizeof(backward), &number) == HEADSET_ADVERT_MINE && number == 0x61);
    uint8_t cxw[12] = { 'C', 'X', 'W', 0x01, 0x01, 0x05 };
    memcpy(cxw + 6, bytes, 6);
    assert(headset_advert_read(&address, cxw, sizeof(cxw), &number) == HEADSET_ADVERT_UNSUPPORTED);
    backward[20] ^= 1; /* a neighbour's headset */
    cxw[8] ^= 1;
    forward[0] = 0x4c; /* another maker's packet that happens to have the address */
    assert(headset_advert_read(&address, backward, sizeof(backward), &number) == HEADSET_ADVERT_OTHER && !number);
    assert(headset_advert_read(&address, cxw, sizeof(cxw), &number) == HEADSET_ADVERT_OTHER);
    assert(headset_advert_read(&address, forward, sizeof(forward), &number) == HEADSET_ADVERT_OTHER);
    for (size_t length = 0; length < 22; length++)
        assert(headset_advert_read(&address, backward, length, &number) == HEADSET_ADVERT_OTHER);
    assert(headset_advert_read(&address, NULL, 22, &number) == HEADSET_ADVERT_OTHER);

    /* Leak proof: off is answered at once, a refusal later and only twice, and a later report starts over. */
    headset_leak leak = { 0 };
    double delay;
    assert(headset_leak_report(&leak, 1, 10, &delay) == HEADSET_LEAK_FINE);
    assert(headset_leak_report(&leak, 0, 11, &delay) == HEADSET_LEAK_SEND && delay == 0);
    assert(headset_leak_report(&leak, 0, 11.5, &delay) == HEADSET_LEAK_WAIT);
    assert(headset_leak_report(&leak, 1, 12, &delay) == HEADSET_LEAK_FINE);
    assert(headset_leak_report(&leak, 2, 200, &delay) == HEADSET_LEAK_SEND && delay == 0); /* the vocal mode */
    assert(headset_leak_report(&leak, 2, 201, &delay) == HEADSET_LEAK_SEND && delay == 5);
    assert(headset_leak_report(&leak, 0, 203, &delay) == HEADSET_LEAK_WAIT);
    assert(headset_leak_report(&leak, 0, 207, &delay) == HEADSET_LEAK_GIVE_UP);
    assert(headset_leak_report(&leak, 0, 230, &delay) == HEADSET_LEAK_GIVE_UP);
    assert(headset_leak_report(&leak, 0, 280, &delay) == HEADSET_LEAK_SEND && delay == 0);
    /* Something that keeps switching it off gets an answer less and less often. */
    double time = 1000, last = 0;
    leak = (headset_leak) { 0 };
    for (int i = 0; i < 12; i++) {
        assert(headset_leak_report(&leak, 0, time, &delay) == HEADSET_LEAK_SEND && delay >= last && delay <= 300);
        last = delay;
        time += delay + 1;
        assert(headset_leak_report(&leak, 1, time, &delay) == HEADSET_LEAK_FINE);
        time += 1;
    }
    assert(last == 300);

    unsigned mode;
    assert(headset_state_read(headset_state_pack(HEADSET_MODE_ANC), &mode) && mode == HEADSET_MODE_ANC);
    assert(!headset_state_read(0, &mode) && !headset_state_read(2, &mode));
    assert(headset_request_read(headset_request_pack(HEADSET_MODE_TRANSPARENCY, 7)) == HEADSET_MODE_TRANSPARENCY);
    assert(headset_request_pack(1, 1) != headset_request_pack(1, 2));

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
