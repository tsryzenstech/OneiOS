// SPDX-License-Identifier: GPL-3.0-or-later
// Which rear sensor feeds the one multiplexed stream, and when to change it.
// A change closes one HAL camera and opens another, so the picture stands
// still for about half a second (SM-S928B, 24C69: 0.40 to 0.56 s from the
// request to the acknowledged start). A zoom that sweeps over the 3x mark and
// back therefore cost two of them. BW already crops the delivered frame to the
// asked zoom, so a longer lens can wait until the zoom rests, and the change
// then goes straight to the last lens asked for.
#define ONEIOS_LENS_REST_NS 200000000ull    // the running lens still covers the view
#define ONEIOS_LENS_WIDEN_NS 80000000ull    // it does not: find out where the zoom is going
#define ONEIOS_LENS_WIDEN_MAX_NS 200000000ull

static uint32_t g_oneios_ultrawide_ratio_milli; // 35 mm equivalents, ultra-wide over wide; 0 = unknown

static void oneios_set_ultrawide_ratio(double ultra, double wide) {
  double ratio = wide > 0 ? ultra / wide : 0;
  __atomic_store_n(&g_oneios_ultrawide_ratio_milli,
      ratio >= 0.4 && ratio < 0.95 ? (uint32_t)lround(ratio * 1000) : 0u, __ATOMIC_RELAXED);
}
// The zoom, relative to the wide lens, at which a sensor shows its whole field.
static float oneios_lens_base(uint32_t role) {
  if (role == ONEIOS_ROLE_TELE3) return 3.0f;
  if (role == ONEIOS_ROLE_TELE5) return 5.0f;
  if (role == ONEIOS_ROLE_ULTRAWIDE) {
    uint32_t milli = __atomic_load_n(&g_oneios_ultrawide_ratio_milli, __ATOMIC_RELAXED);
    return milli ? milli / 1000.0f : 0.5f;
  }
  return 1.0f;
}
static uint8_t oneios_lens_for_zoom(float optical) {
  if (optical < 0.95f) return ONEIOS_ROLE_ULTRAWIDE;
  if (optical < 2.95f) return ONEIOS_ROLE_WIDE;
  return optical < 4.95f ? ONEIOS_ROLE_TELE3 : ONEIOS_ROLE_TELE5;
}
// Can the running lens be cropped to this zoom? An ultra-wide without a known
// field of view cannot: its crop would be a guess.
static bool oneios_lens_covers(uint8_t role, float optical) {
  if (role == ONEIOS_ROLE_ULTRAWIDE)
    return __atomic_load_n(&g_oneios_ultrawide_ratio_milli, __ATOMIC_RELAXED) != 0;
  return optical >= oneios_lens_base(role) - 0.051f;
}
static float oneios_lens_zoom(uint8_t role, float optical) {
  return fminf(fmaxf(optical / oneios_lens_base(role), 1.0f), 20.0f);
}
static void oneios_switch_lens_locked(struct StreamState *state, int fd, uint8_t role) {
  state->pendingRole = 0;
  if (role == state->role) return;
  state->role = role;
  state->zoomFactor = oneios_lens_zoom(role, state->opticalZoom);
  oneios_send_u8_ctrl(fd, ONEIOS_OP_SELECT_ROLE, role);
  // Let the camera graph crop the native lens frame. A HAL zoom as well would
  // crop stills twice, and works differently per physical sensor.
  oneios_send_u32_ctrl(fd, ONEIOS_OP_ZOOM, 1000u);
}
// Runs for each preview frame, since iOS stops reporting a zoom that rests.
static void oneios_settle_lens_locked(struct StreamState *state, int fd, uint64_t now) {
  if (!state->pendingRole) return;
  uint64_t rest = now - state->zoomMovedAt;
  bool due = oneios_lens_covers(state->role, state->opticalZoom)
      ? rest >= ONEIOS_LENS_REST_NS
      : rest >= ONEIOS_LENS_WIDEN_NS || now - state->lensAskedAt >= ONEIOS_LENS_WIDEN_MAX_NS;
  if (due) oneios_switch_lens_locked(state, fd, state->pendingRole);
}
static void oneios_apply_rear_zoom_and_lens_locked(struct StreamState *state, int fd, float totalZoom,
                                                   float wideBase, uint64_t now) {
  // A standalone ultra-wide or tele stream reports lens-relative zoom, including 1x at its native FOV.
  if (state->front || (wideBase <= 0 && state->physicalRole != ONEIOS_ROLE_WIDE)) {
    state->pendingRole = 0;
    state->zoomFactor = totalZoom < 1.0f ? 1.0f : (totalZoom > 10.0f ? 10.0f : totalZoom);
    oneios_send_u32_ctrl(fd, ONEIOS_OP_ZOOM, 1000u);
    return;
  }
  float optical = wideBase > 0 ? totalZoom / wideBase : totalZoom;
  if (!state->role) state->role = ONEIOS_ROLE_WIDE;
  if (optical != state->opticalZoom) state->zoomMovedAt = now;
  state->opticalZoom = optical;
  state->zoomFactor = oneios_lens_zoom(state->role, optical);
  uint8_t wanted = oneios_lens_for_zoom(optical);
  if (wanted == state->role) {
    state->pendingRole = 0;
    return;
  }
  if (!state->pendingRole) state->lensAskedAt = now;
  state->pendingRole = wanted;
  oneios_settle_lens_locked(state, fd, now);
}
