// SPDX-License-Identifier: GPL-3.0-or-later
// Times and places of the camera's frames. Plain C, compiled into ISP.mediacapture and frames_test.c.
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>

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

// The camera helper's picture ring (runtime/bridges/camera/ring.rs), mapped read-only. xnuhost passes its descriptor
// over the camera socket and then names the place of each preview instead of sending its pixels.
enum { ONEIOS_RING_PAGE = 4096, ONEIOS_RING_LATEST = 24 };
struct oneios_ring {
  const uint8_t *at;
  size_t size;
  bool offered;  // the host knows these records, mapped or not
};
// The record of tag 4, as it is on the wire.
struct oneios_place {
  uint64_t ts, offset, sequence;
  uint32_t lock, width, height, reserved;
};
_Static_assert(sizeof(struct oneios_place) == 40, "the wire record of tag 4");

static void oneios_ring_unmap(struct oneios_ring *ring) {
  if (ring->at) munmap((void *)ring->at, ring->size);
  ring->at = NULL;
  ring->size = 0;
}

// Maps the ring of `fd`, which stays the caller's. False: the pictures go on over the socket.
static bool oneios_ring_map(struct oneios_ring *ring, int fd, uint64_t size) {
  oneios_ring_unmap(ring);
  ring->offered = true;
  if (fd < 0 || size <= 2 * ONEIOS_RING_PAGE || size > (1u << 30)) return false;
  void *at = mmap(NULL, (size_t)size, PROT_READ, MAP_SHARED, fd, 0);
  if (at == MAP_FAILED) return false;
  if (memcmp(at, "OCRING1", 8)) {
    munmap(at, (size_t)size);
    return false;
  }
  ring->at = at;
  ring->size = (size_t)size;
  return true;
}

// The NV12 picture at `place`, or NULL if that is not a whole `width` x `height` one inside the ring.
static const uint8_t *oneios_ring_picture(const struct oneios_ring *ring, const struct oneios_place *place,
                                          uint32_t width, uint32_t height) {
  uint64_t bytes = (uint64_t)width * height * 3 / 2;
  if (!ring->at || place->width != width || place->height != height || (place->lock & 1) ||
      place->offset < 2 * ONEIOS_RING_PAGE || place->offset % ONEIOS_RING_PAGE || place->offset > ring->size ||
      bytes > ring->size - place->offset)
    return NULL;
  return ring->at + place->offset;
}

// Whether the picture was still whole after it was read: the helper changes the lock when it writes there again.
static bool oneios_ring_whole(const struct oneios_ring *ring, const struct oneios_place *place) {
  __atomic_thread_fence(__ATOMIC_ACQUIRE);
  const uint8_t *lock = ring->at + place->offset - ONEIOS_RING_PAGE;
  return __atomic_load_n((const uint32_t *)(const void *)lock, __ATOMIC_RELAXED) == place->lock;
}

// Two newer pictures are there already: this one would only add to the delay. One is normal jitter.
static bool oneios_ring_behind(const struct oneios_ring *ring, const struct oneios_place *place) {
  const uint8_t *latest = ring->at + ONEIOS_RING_LATEST;
  return __atomic_load_n((const uint64_t *)(const void *)latest, __ATOMIC_ACQUIRE) >> 8 > place->sequence + 1;
}

// One byte of the stream, and the descriptor that came with it (-1: none).
static bool oneios_read_tag(int fd, uint8_t *tag, int *passed) {
  *passed = -1;
  for (;;) {
    union {
      struct cmsghdr align;
      uint8_t bytes[CMSG_SPACE(sizeof(int))];
    } control;
    struct iovec vector = {tag, 1};
    struct msghdr message;
    memset(&message, 0, sizeof(message));
    message.msg_iov = &vector;
    message.msg_iovlen = 1;
    message.msg_control = control.bytes;
    message.msg_controllen = sizeof(control.bytes);
    ssize_t got = recvmsg(fd, &message, 0);
    if (got < 0 && errno == EINTR) continue;
    if (got != 1) return false;
    struct cmsghdr *header = message.msg_controllen ? CMSG_FIRSTHDR(&message) : NULL;
    if (header && header->cmsg_level == SOL_SOCKET && header->cmsg_type == SCM_RIGHTS &&
        header->cmsg_len >= CMSG_LEN(sizeof(int)))
      memcpy(passed, CMSG_DATA(header), sizeof(int));
    return true;
  }
}
