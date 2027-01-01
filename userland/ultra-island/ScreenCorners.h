/* SPDX-License-Identifier: MIT */
#ifndef ONEIOS_SCREEN_CORNERS_H
#define ONEIOS_SCREEN_CORNERS_H

/* Both run from the library's constructor, before the program's main: they send no message to a UIKit class. */
void oneios_install_screen_corners(void);   /* SpringBoard */
void oneios_install_keyboard_corners(void); /* SpringBoard and InputUI */

#endif
