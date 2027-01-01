/* The head turn of a Face ID enrolment (userland/ikernel-faceid/turn.h), on any host. */
#include "../ikernel-faceid/turn.h"
#include <stdio.h>
#include <string.h>

static int bad;
#define CHECK(c) do { if (!(c)) { printf("face_turn: line %d: %s\n", __LINE__, #c); bad = 1; } } while (0)

static uint32_t seen;

/* one look; its wanted print is made */
static enum turn_want
look(struct turn *t, double yaw, double pitch)
{
	int k;
	enum turn_want w = turn_look(t, yaw, pitch, &k);
	if (k >= 0) {
		seen |= 1u << k;
	}
	turn_keep(t, w, k);
	return w;
}

static int
prints(const struct turn *t)
{
	return t->centre + turn_bits(t->near) + turn_bits(t->wide);
}

/* a circle of the head around a straight look of (yaw0, pitch0) */
static void
circle(struct turn *t, double yaw0, double pitch0, double size, double from, double to, int steps)
{
	for (int i = 0; i <= steps; i++) {
		double a = from + (to - from) * i / steps;
		look(t, yaw0 + size * cos(a), pitch0 - size * sin(a));
	}
}

int
main(void)
{
	const double pi = 3.14159265358979323846;
	/* a phone held low: pitch 0.25 is this face's straight look */
	struct turn t = { 0 };
	seen = 0;
	for (int i = 0; i < TURN_SETTLE - 1; i++) {
		CHECK(look(&t, 0.02, 0.25) == TURN_NOTHING);
	}
	CHECK(look(&t, 0.02, 0.25) == TURN_CENTRE);
	for (int i = 0; i < 200; i++) {
		CHECK(look(&t, 0.02 + 0.03 * (i % 3 - 1), 0.25) == TURN_NOTHING);   /* looking straight on is no turn */
	}
	CHECK(prints(&t) == 1 && seen == 0);
	/* eight looks to the same side: the old enrolment ended here */
	circle(&t, 0.02, 0.25, 0.2, -0.3, 0.3, 8);
	CHECK(turn_bits(seen) <= 3 && turn_percent(seen, 0, prints(&t)) < 10);
	/* half a circle is half a circle */
	seen = 0;
	circle(&t, 0.02, 0.25, 0.2, 0, pi, 60);
	CHECK(turn_bits(seen) == 9 && turn_percent(seen, 0, prints(&t)) < 30);
	CHECK(turn_percent(seen, 1, prints(&t)) < 100);
	circle(&t, 0.02, 0.25, 0.2, pi, 2 * pi, 60);
	CHECK(seen == 0xffff && turn_percent(seen, 0, prints(&t)) == 49);       /* the first scan never says 100 */
	CHECK(t.near == 0xffff && t.wide == 0 && prints(&t) == 1 + TURN_SECTORS);
	/* the second scan, wider: eight more prints, then none */
	seen = 0;
	circle(&t, 0.02, 0.25, 0.4, 0, 2 * pi, 120);
	CHECK(prints(&t) == TURN_PRINTS && turn_percent(seen, 1, prints(&t)) == 100);
	circle(&t, 0.02, 0.25, 0.5, 0, 4 * pi, 240);
	CHECK(prints(&t) == TURN_PRINTS);
	/* a few frames a second: 12 looks for the whole circle still fill the second scan */
	seen = 0;
	circle(&t, 0.02, 0.25, 0.15, 0, 2 * pi, 12);
	CHECK(turn_percent(seen, 1, prints(&t)) == 100);
	CHECK(turn_percent(seen, 1, TURN_ENOUGH - 1) < 100);
	/* the sides */
	int k;
	struct turn s = { .samples = TURN_SETTLE, .centre = 1 };
	CHECK(turn_look(&s, 0.3, 0, &k) == TURN_NEAR && k == 0);
	CHECK(turn_look(&s, 0, -0.3, &k) == TURN_NEAR && k == 4);               /* up */
	CHECK(turn_look(&s, -0.3, 0.001, &k) == TURN_NEAR && k == 8);
	CHECK(turn_look(&s, 0, 0.3, &k) == TURN_NEAR && k == 12);               /* down */
	CHECK(turn_eighth(15) == 0 && turn_eighth(0) == 0 && turn_eighth(1) == 1 && turn_eighth(14) == 7);
	/* nobody gets stuck: a detector that never says "straight" still gives a first print; no angle at all is no look */
	struct turn odd = { 0 };
	int centre = 0;
	for (int i = 0; i < TURN_PATIENCE + TURN_SETTLE; i++) {
		centre |= look(&odd, 0.5, 0) == TURN_CENTRE;
	}
	CHECK(centre);
	CHECK(turn_look(&odd, NAN, 0, &k) == TURN_NOTHING && k == -1);
	if (!bad) {
		puts("face_turn: ok");
	}
	return bad;
}
