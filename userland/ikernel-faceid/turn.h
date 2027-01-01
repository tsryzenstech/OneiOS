// SPDX-License-Identifier: APSL-2.0
/*
 * The turn of the head an enrolment asks for, and which faceprints it still wants. Plain C without any Apple header:
 * faceunlockd.m uses it, and userland/tests/face_turn.c runs it on any host.
 *
 * Angles are Vision's, in radians: yaw, and pitch + for looking down. A phone held low sees every face "looking down",
 * so directions count from the face's own straight look (the mean of its first TURN_SETTLE samples), as Apple's ring does.
 */
#ifndef ONEIOS_FACE_TURN_H
#define ONEIOS_FACE_TURN_H
#include <math.h>
#include <stdint.h>

#define TURN_SECTORS    16
#define TURN_SETTLE     6       /* samples of the straight look */
#define TURN_STRAIGHT   0.20    /* a straight look has less yaw than this ... */
#define TURN_PATIENCE   40      /* ... unless the detector never says so: then any look is taken after so many samples */
#define TURN_LEAST      0.105   /* 6 degrees: from here on BiometricKitUI's ring fills (-[BKUIPearlEnrollView setPitch:yaw:]) */
#define TURN_SEEN       0.06    /* ... and from here on a look counts for its direction: their straight and ours differ a little */
#define TURN_WIDE       0.30    /* 17 degrees: a second print of the same side */
/* one straight, one for each of 16 directions, one more for each of 8 sides turned wide */
#define TURN_PRINTS     (1 + TURN_SECTORS + TURN_SECTORS / 2)
#define TURN_ENOUGH     6       /* the straight one and five directions: what "Done" and Apple's partial capture may keep */

enum turn_want { TURN_NOTHING, TURN_CENTRE, TURN_NEAR, TURN_FAR };

struct turn {
	double yaw0, pitch0;    /* the straight look */
	int samples, looked;
	int centre;             /* its print is taken */
	uint32_t near, wide;    /* directions whose prints are taken */
};

/* The direction of a look, counter-clockwise from "yaw +": 0 yaw +, 4 up, 8 yaw -, 12 down. -1: straight, or the straight
 * look is not known yet. */
static inline int
turn_sector(const struct turn *t, double yaw, double pitch, double *size)
{
	double x = yaw - t->yaw0, y = t->pitch0 - pitch, r = hypot(x, y);
	if (size) {
		*size = r;
	}
	if (t->samples < TURN_SETTLE || !(r >= TURN_SEEN)) {
		return -1;
	}
	int k = (int)lround(atan2(y, x) * TURN_SECTORS / (2 * 3.14159265358979323846));
	return (k + TURN_SECTORS) % TURN_SECTORS;
}

/* One look at the face: its direction, and the print wanted of it. */
static inline enum turn_want
turn_look(struct turn *t, double yaw, double pitch, int *sector)
{
	*sector = -1;
	if (!isfinite(yaw) || !isfinite(pitch)) {
		return TURN_NOTHING;
	}
	if (t->samples < TURN_SETTLE) {
		t->looked++;
		if (fabs(yaw) >= TURN_STRAIGHT && t->looked < TURN_PATIENCE) {
			return TURN_NOTHING;
		}
		t->samples++;
		t->yaw0 += (yaw - t->yaw0) / t->samples;
		t->pitch0 += (pitch - t->pitch0) / t->samples;
		if (t->samples < TURN_SETTLE) {
			return TURN_NOTHING;
		}
	}
	double size = 0;
	int k = turn_sector(t, yaw, pitch, &size);
	*sector = k;
	if (!t->centre) {
		return size < TURN_LEAST ? TURN_CENTRE : TURN_NOTHING;  /* the straight print comes first */
	}
	if (k < 0 || size < TURN_LEAST) {
		return TURN_NOTHING;
	}
	if (!(t->near & (1u << k))) {
		return TURN_NEAR;
	}
	return size >= TURN_WIDE && !(t->wide & (1u << (k / 2))) ? TURN_FAR : TURN_NOTHING;
}

/* The print turn_look wanted was made and kept. */
static inline void
turn_keep(struct turn *t, enum turn_want want, int sector)
{
	if (want == TURN_CENTRE) {
		t->centre = 1;
	} else if (want == TURN_NEAR && sector >= 0) {
		t->near |= 1u << sector;
	} else if (want == TURN_FAR && sector >= 0) {
		t->wide |= 1u << (sector / 2);
	}
}

static inline int
turn_bits(uint32_t v)
{
	int n = 0;
	for (; v; v &= v - 1) {
		n++;
	}
	return n;
}

/* The eighth of the circle a sector is in, as Apple's ring fills by eighths. */
static inline int
turn_eighth(int sector)
{
	return ((sector + 1) / 2) % (TURN_SECTORS / 2);
}

/*
 * What Apple's screen is told of its two scans: 0..49 in the first one, 50..100 in the second. Its own ring ends the first
 * scan. The second ends with a full ring AND 100 here, so this must not ask for more than that ring: its idea of straight
 * differs a little from ours, a look near a border counts for the neighbour there, and 6 of 8 eighths are enough.
 */
static inline int
turn_percent(uint32_t sectors, int second, int prints)
{
	if (!second) {
		return turn_bits(sectors) * 49 / TURN_SECTORS;
	}
	uint32_t eighths = 0;
	for (int k = 0; k < TURN_SECTORS; k++) {
		if (sectors & (1u << k)) {
			eighths |= 1u << turn_eighth(k);
		}
	}
	int n = turn_bits(eighths);
	return n >= 6 && prints >= TURN_ENOUGH ? 100 : 50 + (n > 6 ? 6 : n) * 8;
}

#endif
