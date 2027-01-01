// SPDX-License-Identifier: GPL-3.0-or-later
// Host test of frames.inc, as it is compiled into ISP.mediacapture.
#define _GNU_SOURCE
#include <assert.h>
#include <stdlib.h>
#include <unistd.h>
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

static void send_with_fd(int to, uint8_t byte, int fd) {
  union {
    struct cmsghdr align;
    uint8_t bytes[CMSG_SPACE(sizeof(int))];
  } control = {0};
  struct iovec vector = {&byte, 1};
  struct msghdr message = {0};
  message.msg_iov = &vector;
  message.msg_iovlen = 1;
  message.msg_control = control.bytes;
  message.msg_controllen = sizeof(control.bytes);
  struct cmsghdr *header = CMSG_FIRSTHDR(&message);
  header->cmsg_level = SOL_SOCKET;
  header->cmsg_type = SCM_RIGHTS;
  header->cmsg_len = CMSG_LEN(sizeof(int));
  memcpy(CMSG_DATA(header), &fd, sizeof(int));
  assert(sendmsg(to, &message, 0) == 1);
}

// Two slots of a 64x64 picture, as ring.rs lays them out: a page of header, then a page of lock and the picture.
static void pictures_are_read_out_of_the_ring(void) {
  enum { SLOT = 2 * ONEIOS_RING_PAGE, SIZE = ONEIOS_RING_PAGE + 3 * ONEIOS_RING_PAGE * 2 };
  char path[] = "/tmp/oneios-ring-test-XXXXXX";
  int file = mkstemp(path);
  assert(file >= 0 && !unlink(path) && !ftruncate(file, SIZE));
  uint8_t *writer = mmap(NULL, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
  assert(writer != MAP_FAILED);

  struct oneios_ring ring = {0};
  assert(!oneios_ring_map(&ring, file, SIZE) && ring.offered && !ring.at);  // no magic yet
  memcpy(writer, "OCRING1", 8);
  uint32_t lock = 2;
  memcpy(writer + ONEIOS_RING_PAGE, &lock, 4);
  memset(writer + SLOT, 7, 64 * 64 * 3 / 2);
  uint64_t latest = 5 << 8;
  memcpy(writer + ONEIOS_RING_LATEST, &latest, 8);

  int pair[2], passed;
  uint8_t tag;
  assert(!socketpair(AF_UNIX, SOCK_STREAM, 0, pair));
  assert(write(pair[0], "\0", 1) == 1);
  assert(oneios_read_tag(pair[1], &tag, &passed) && tag == 0 && passed == -1);
  send_with_fd(pair[0], 5, file);
  assert(oneios_read_tag(pair[1], &tag, &passed) && tag == 5 && passed >= 0 && passed != file);
  assert(oneios_ring_map(&ring, passed, SIZE));
  close(passed);
  close(pair[0]);
  assert(!oneios_read_tag(pair[1], &tag, &passed));
  close(pair[1]);

  struct oneios_place place = {.ts = 1, .offset = SLOT, .sequence = 5, .lock = 2, .width = 64, .height = 64};
  const uint8_t *picture = oneios_ring_picture(&ring, &place, 64, 64);
  assert(picture && picture[0] == 7 && picture[64 * 64 * 3 / 2 - 1] == 7);
  assert(oneios_ring_whole(&ring, &place) && !oneios_ring_behind(&ring, &place));
  latest = 6 << 8;
  memcpy(writer + ONEIOS_RING_LATEST, &latest, 8);
  assert(!oneios_ring_behind(&ring, &place));
  latest = 7 << 8;
  memcpy(writer + ONEIOS_RING_LATEST, &latest, 8);
  assert(oneios_ring_behind(&ring, &place));
  lock = 4;
  memcpy(writer + ONEIOS_RING_PAGE, &lock, 4);
  assert(!oneios_ring_whole(&ring, &place));

  // Nothing outside the ring is ever read, whatever the record says.
  struct oneios_place bad = place;
  assert(!oneios_ring_picture(&ring, &bad, 64, 32));
  bad.lock = 3;
  assert(!oneios_ring_picture(&ring, &bad, 64, 64));
  const uint64_t offsets[] = {0, ONEIOS_RING_PAGE, SLOT + 1, SIZE - ONEIOS_RING_PAGE, SIZE, UINT64_MAX - 4095};
  for (size_t i = 0; i < sizeof(offsets) / sizeof(*offsets); ++i) {
    bad = place;
    bad.offset = offsets[i];
    assert(!oneios_ring_picture(&ring, &bad, 64, 64));
  }
  oneios_ring_unmap(&ring);
  assert(!oneios_ring_picture(&ring, &place, 64, 64));
  munmap(writer, SIZE);
  close(file);
}

int main(void) {
  the_first_frame_does_not_set_the_clock();
  a_slow_frame_keeps_its_time();
  stills_and_odd_stamps();
  pictures_are_read_out_of_the_ring();
  return 0;
}
