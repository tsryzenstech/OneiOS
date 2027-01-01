// SPDX-License-Identifier: GPL-3.0-or-later
// Host test of frames.inc, as it is compiled into ISP.mediacapture.
#include <assert.h>
#include "frames.inc"

#define MS 1000000LL

static void the_first_frame_does_not_set_the_clock(void) {
  // The first frame arrives 130 ms late, the next ones 10 ms after their stamp. The clocks are 5 s apart.
  struct oneios_frame_clock clock = {0};
  const int64_t apart = 5000 * MS, start = 1000 * MS, period = 33 * MS;
  int64_t last = 0, late = 0;
  for (int i = 0; i < 30; ++i) {
    int64_t ts = start + i * period;
    int64_t now = ts + apart + (i ? 10 : 130) * MS;
    int64_t pts = oneios_frame_pts(&clock, 0, ts, now);
    assert(pts > last);
    if (i) assert(pts - last >= period / 2);
    last = pts;
    late = pts - now;
  }
  assert(late == 0);  // not 120 ms in the future
}

static void a_slow_frame_keeps_its_time(void) {
  struct oneios_frame_clock clock = {0};
  assert(oneios_frame_pts(&clock, 0, 100 * MS, 110 * MS) == 110 * MS);
  assert(oneios_frame_pts(&clock, 0, 133 * MS, 143 * MS) == 143 * MS);
  // 40 ms late: the time stays one period after the last, so the motion stays even.
  assert(oneios_frame_pts(&clock, 0, 166 * MS, 216 * MS) == 176 * MS);
}

static void stills_and_odd_stamps(void) {
  struct oneios_frame_clock clock = {0};
  assert(oneios_frame_pts(&clock, 1, 100 * MS, 400 * MS) == 400 * MS);
  assert(!clock.known);
  assert(oneios_frame_pts(&clock, 0, 200 * MS, 210 * MS) == 210 * MS);
  // A slow still takes the previews' clock and does not change it.
  assert(oneios_frame_pts(&clock, 1, 900 * MS, 1200 * MS) == 910 * MS);
  assert(clock.offset == 10 * MS);
  // Equal, backward and missing stamps still rise.
  int64_t a = oneios_frame_pts(&clock, 0, 200 * MS, 220 * MS);
  int64_t b = oneios_frame_pts(&clock, 0, 150 * MS, 230 * MS);
  int64_t c = oneios_frame_pts(&clock, 0, 0, 240 * MS);
  assert(a > 210 * MS && b > a && c == 240 * MS);
}

int main(void) {
  the_first_frame_does_not_set_the_clock();
  a_slow_frame_keeps_its_time();
  stills_and_odd_stamps();
  return 0;
}
