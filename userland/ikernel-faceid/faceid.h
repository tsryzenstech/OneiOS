// SPDX-License-Identifier: MIT
/* What faceid.m and fingerprint.m, the two halves of liboneios-faceid.dylib, use of each other. */
#import <UIKit/UIKit.h>

#pragma GCC visibility push(hidden)

/* faceid.m */
extern int pads_up;                     /* PIN pad views in a window now (SpringBoard's main thread) */
UIView *pad_view(void);                 /* the one shown last, nil when none is */
void say(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
BOOL replace(Class cls, const char *name, IMP mine, IMP *orig);
/* whether -[cls name] is there and returns `result` and takes `args` (simple type codes), as a hook of it expects */
BOOL is_typed(Class cls, const char *name, char result, const char *args);
void lock_matched(void);
void lock_failed(void);
void reload_pane(id controller);

/* fingerprint.m; both do nothing when xnuhost serves no sensor (ikernel-fingerprint) */
void finger_start(BOOL springboard);
void finger_update(void);               /* SpringBoard: the lock, the screen or the PIN pad changed (main thread) */
void finger_screen(BOOL on);

#pragma GCC visibility pop
