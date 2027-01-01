// SPDX-License-Identifier: GPL-3.0-or-later
// Times of the camera's frames. Plain C, compiled into ISP.mediacapture and frames_test.c.
#include <stdbool.h>
#include <stdint.h>

// The HAL stamps frames with the phone's boot clock, iOS times them with its host clock. Both run at one rate, a
// constant apart. That constant is taken from the frame that came through fastest, not from the first: the first one
// waits for the graph to start, and a clock set by it puts every later frame in the future, where the viewfinder's
// image queue holds it back.
struct oneios_frame_clock {
  int64_t offset;
  int64_t lastTs[2], lastPts[2];  // by tag: 0 preview, 1 still
  bool known, seen[2];
};

// The host time, in ns, of a frame stamped `ts` that is here at `now`. Rising for each tag. A later correction of the
// offset is caught up with at twice the frame rate at most, so that a recording has no two frames at one time.
static int64_t oneios_frame_pts(struct oneios_frame_clock *clock, unsigned tag, int64_t ts, int64_t now) {
  int64_t pts = now;
  if (ts > 0) {
    int64_t offset = now - ts;
    if (clock->known && clock->offset < offset) offset = clock->offset;
    // A still is developed and copied for longer than a preview: it says nothing about the clocks.
    if (tag == 0) {
      clock->offset = offset;
      clock->known = true;
    }
    pts = ts + offset;
  }
  if (clock->seen[tag]) {
    int64_t step = ts > clock->lastTs[tag] ? (ts - clock->lastTs[tag]) / 2 : 0;
    int64_t floor = clock->lastPts[tag] + (step > 0 ? step : 1);
    if (pts < floor) pts = floor;
  }
  clock->seen[tag] = true;
  clock->lastTs[tag] = ts;
  clock->lastPts[tag] = pts;
  return pts;
}
