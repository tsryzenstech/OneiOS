// SPDX-License-Identifier: MIT
/*
 * The phone's own fingerprint sensor for iOS's lock screen, beside Face ID (xnuhost's finger_link.rs has the protocol and
 * the other end; docs/hardware.md 7j). /dev/oneios-finger is there only with ikernel-fingerprint on: without it nothing here
 * hooks anything, and in SpringBoard nothing does before a finger is enrolled.
 *
 * SECURITY: a finger opens the lock only through OneiOSPasscodeUnlockByFinger (liboneios-passcode), after the sensor's own
 * MATCH. liboneios-passcode refuses it until the passcode was typed once since SpringBoard started, and after five misses or
 * the sensor's lockout until it is typed again. Nothing here reads or keeps the passcode, and no finger's data ever reaches
 * iOS: it gets a number per finger.
 *
 * In SpringBoard the sensor is on, and its circle drawn, while a finger is enrolled for iOS, the screen is on, the phone is
 * locked, and the lock screen's main page or the PIN pad is up. Nothing polls: each of these is an event. Over the pad's
 * keys the circle is a faint outline that lets every touch through: a key is typed as ever, and a known finger that types it
 * opens the phone. The circle swells while the sensor reads (PICTURE), turns green or red with the answer, and the phone
 * taps, as Touch ID does.
 * In Settings, "Face ID & Passcode" (which asks for the passcode first) has a Fingerprints group: a row per finger, which
 * renames or deletes it, and "Add a Fingerprint". The names are Settings' own (NAMES); the sensor knows numbers only.
 */
#import "faceid.h"
#import <objc/message.h>
#import <objc/runtime.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <notify.h>
#include <poll.h>
#include <unistd.h>

#define DEVICE          "/dev/oneios-finger"
#define CHANGED         "org.oneios.fingerprint.changed"
#define FINGERS_MOST    5
#define NAMES           @"org.oneios.fingerprint.names"
#define READ_SECONDS    0.8     /* the circle stays swollen so long after the last PICTURE */

@interface OIFingerStatus : NSObject
@property (nonatomic, copy) NSArray<NSNumber *> *fingers;
@property (nonatomic) double x, y, radius;      /* shares of the picture; 0: the place is not known */
@end
@implementation OIFingerStatus
@end

static OIFingerStatus *status;          /* nil: no sensor for iOS (main thread) */

/* ---- the link ---- */

static BOOL
finger_say(int fd, const char *line)
{
	size_t n = strlen(line);
	return write(fd, line, n) == (ssize_t)n;
}

static int
finger_open(const char *request)
{
	int fd = open(DEVICE, O_RDWR | O_CLOEXEC);
	if (fd < 0) {
		if (errno != ENOENT) {
			say("finger: %s: %s", DEVICE, strerror(errno));
		}
		return -1;
	}
	if (!finger_say(fd, request)) {
		close(fd);
		return -1;
	}
	return fd;
}

/* the next line; NO at the end of the connection */
static BOOL
finger_line(int fd, char *buf, size_t size)
{
	size_t n = 0;
	for (;;) {
		char c;
		ssize_t r = read(fd, &c, 1);
		if (r < 0 && errno == EINTR) {
			continue;
		}
		if (r <= 0) {
			return NO;
		}
		if (c == '\n') {
			buf[n] = 0;
			return YES;
		}
		if (n < size - 1) {
			buf[n++] = c;
		}
	}
}

/* one request with its lines, on a thread of its own; `each` runs on the main thread, nil at the end. Returns the
 * descriptor, which finger_stop takes until then, or -1 */
static int
finger_run(const char *request, void (^each)(const char *line))
{
	int fd = finger_open(request);
	if (fd < 0) {
		return -1;
	}
	dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
		char buf[256];
		while (finger_line(fd, buf, sizeof(buf))) {
			NSString *line = [NSString stringWithUTF8String:buf];
			if (line) {
				dispatch_async(dispatch_get_main_queue(), ^{ each(line.UTF8String); });
			}
		}
		/* (closed on the main thread too: a stop there never meets a number that was given out again) */
		dispatch_async(dispatch_get_main_queue(), ^{
			each(NULL);
			close(fd);
		});
	});
	return fd;
}

/* any byte ends the request under way; its thread closes the descriptor */
static void
finger_stop(int fd)
{
	finger_say(fd, "\n");
}

static OIFingerStatus *
parse_status(const char *line)
{
	double x, y, radius;
	int used = 0;
	if (sscanf(line, "STATUS %lf %lf %lf%n", &x, &y, &radius, &used) != 3) {
		return nil;
	}
	NSMutableArray *fingers = [NSMutableArray array];
	const char *p = line + used;
	int finger, n;
	while (sscanf(p, " %d%n", &finger, &n) == 1) {
		[fingers addObject:@(finger)];
		p += n;
	}
	OIFingerStatus *s = [[OIFingerStatus alloc] init];
	s.fingers = fingers;
	s.x = x;
	s.y = y;
	s.radius = radius;
	return s;
}

static void
ask_status(void (^then)(void))
{
	__block BOOL told = NO;
	finger_run("STATUS\n", ^(const char *line) {
		OIFingerStatus *s = line ? parse_status(line) : nil;
		if (s) {
			status = s;
			told = YES;
		} else if (line) {
			say("finger: %s", line);
		} else if (told) {
			then();
		}
	});
}

/* ---- the circle ---- */

@interface OIFingerCircle : UIView
@end

enum circle_answer { CIRCLE_WAITS, CIRCLE_KNOWN, CIRCLE_UNKNOWN };

@implementation OIFingerCircle {
	UIImageView *_glyph;
	UIColor *_color, *_fill;
	unsigned _reads;
	BOOL _read;
}
- (instancetype)initWithFrame:(CGRect)frame
{
	if ((self = [super initWithFrame:frame])) {
		self.userInteractionEnabled = NO;
		self.isAccessibilityElement = YES;
		self.accessibilityLabel = @"Fingerprint sensor";
		_glyph = [[UIImageView alloc] initWithImage:[UIImage systemImageNamed:@"touchid"]];
		_glyph.contentMode = UIViewContentModeScaleAspectFit;
		[self addSubview:_glyph];
		self.layer.borderWidth = 1.5;
	}
	return self;
}
/* put over the sensor in a view that fills the picture or is moved in it */
- (void)placeIn:(UIView *)view
{
	UIWindow *w = view.window;
	CGSize size = w.bounds.size;
	self.hidden = !w || !status || status.radius <= 0 || size.width > size.height;
	if (self.hidden) {
		return;
	}
	CGFloat r = status.radius * size.width;
	CGPoint at = [view convertPoint:CGPointMake(status.x * size.width, status.y * size.height) fromView:nil];
	self.bounds = CGRectMake(0, 0, 2 * r, 2 * r);   /* (not the frame: it may be swollen now) */
	self.center = at;
	self.layer.cornerRadius = r;
	_glyph.frame = CGRectInset(self.bounds, r * 0.45, r * 0.45);
}
- (void)color:(UIColor *)color fill:(UIColor *)fill
{
	_color = color;
	_fill = fill;
	[self draw:CIRCLE_WAITS];
}
- (void)draw:(enum circle_answer)answer
{
	UIColor *color = answer == CIRCLE_KNOWN ? UIColor.systemGreenColor : answer == CIRCLE_UNKNOWN ? UIColor.systemRedColor : _color;
	_glyph.tintColor = color;
	self.layer.borderColor = [color colorWithAlphaComponent:answer == CIRCLE_WAITS ? 0.5 : 1].CGColor;
	self.backgroundColor = _fill;
	self.transform = CGAffineTransformIdentity;
}
/* a finger is on the sensor */
- (void)read
{
	unsigned now = ++_reads;
	if (!_read) {
		_read = YES;
		[[[UIImpactFeedbackGenerator alloc] initWithStyle:UIImpactFeedbackStyleLight] impactOccurred];
		[UIView animateWithDuration:0.18 delay:0 options:UIViewAnimationOptionBeginFromCurrentState animations:^{
			[self draw:CIRCLE_WAITS];
			self.transform = CGAffineTransformMakeScale(1.18, 1.18);
			self.backgroundColor = [self->_color colorWithAlphaComponent:0.35];
		} completion:nil];
	}
	__weak OIFingerCircle *circle = self;
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(READ_SECONDS * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
		OIFingerCircle *c = circle;
		if (c && c->_reads == now) {
			[c answer:CIRCLE_WAITS];
		}
	});
}
- (void)answer:(enum circle_answer)answer
{
	unsigned now = ++_reads;
	_read = NO;
	[UIView animateWithDuration:0.2 delay:0 options:UIViewAnimationOptionBeginFromCurrentState
	    animations:^{ [self draw:answer]; } completion:nil];
	if (answer == CIRCLE_WAITS) {
		return;
	}
	[[[UINotificationFeedbackGenerator alloc] init] notificationOccurred:answer == CIRCLE_KNOWN ?
	    UINotificationFeedbackTypeSuccess : UINotificationFeedbackTypeError];
	if (answer == CIRCLE_UNKNOWN) {
		CAKeyframeAnimation *shake = [CAKeyframeAnimation animationWithKeyPath:@"position.x"];
		shake.values = @[ @0, @(-8), @8, @(-5), @5, @0 ];
		shake.additive = YES;
		shake.duration = 0.35;
		[self.layer addAnimation:shake forKey:@"oneiosShake"];
		__weak OIFingerCircle *circle = self;
		dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC / 2), dispatch_get_main_queue(), ^{
			OIFingerCircle *c = circle;
			if (c && c->_reads == now) {
				[c answer:CIRCLE_WAITS];
			}
		});
	}
}
@end

/* =========================================== SpringBoard ================================================================= */

static BOOL (*fp_is_locked)(void);
static BOOL (*fp_allowed)(void);
static BOOL (*fp_unlock)(BOOL open_now);
static void (*fp_missed)(BOOL lockout);

static BOOL screen_on = YES, page_shown, given_up;
static BOOL sensor_locked;              /* the HAL's lockout: ended with the next request, which needs the passcode first */
static __weak UIViewController *page;
static OIFingerCircle *circle;
static int match_fd = -1;
static unsigned match_number;

static void
match_line(unsigned number, const char *line)
{
	if (number != match_number) {
		return;                 /* one that was stopped */
	}
	if (!line) {
		match_fd = -1;
		given_up |= fp_is_locked();     /* (ended by the other side: never asked again at once, or it could go round and round) */
		finger_update();
	} else if (strcmp(line, "READY") == 0) {
		sensor_locked = NO;
	} else if (strncmp(line, "PICTURE", 7) == 0) {
		[circle read];
	} else if (strcmp(line, "MISS") == 0) {
		fp_missed(NO);
		[circle answer:CIRCLE_UNKNOWN];
		lock_failed();
		finger_update();        /* (the fifth: the sensor goes off) */
	} else if (strcmp(line, "MATCH") == 0) {
		BOOL done = fp_unlock(YES);
		if (done) {
			[circle answer:CIRCLE_KNOWN];
			lock_matched();
		}
		given_up = !done;       /* (refused while the passcode's own delay runs: no second try by itself) */
		say("finger: match: unlocked %d", done);
	} else if (strcmp(line, "LOCKOUT") == 0) {
		sensor_locked = YES;
		fp_missed(YES);
		[circle answer:CIRCLE_UNKNOWN];
		lock_failed();
		say("finger: the sensor locked itself: the passcode is next");
	} else {
		given_up = YES;         /* until the screen or the lock screen comes on again */
		say("finger: %s", line);
	}
}

static BOOL
finger_wanted(void)
{
	return status.fingers.count > 0 && screen_on && (page_shown || pads_up > 0) && !given_up && fp_is_locked() &&
	    fp_allowed();
}

/* the circle on the page or over the pad's keys */
static void
circle_show(UIView *view, BOOL pad)
{
	if (!circle) {
		circle = [[OIFingerCircle alloc] initWithFrame:CGRectZero];
	}
	if (circle.superview != view) {
		[circle removeFromSuperview];
		[circle color:pad ? [UIColor colorWithWhite:1 alpha:0.45] : UIColor.whiteColor
		    fill:[UIColor colorWithWhite:0 alpha:pad ? 0 : 0.25]];
		[view addSubview:circle];
		/* (the pad may come in from below: its place again once it has arrived) */
		dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 700 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
			if (circle.superview) {
				[circle placeIn:circle.superview];
			}
		});
	}
	[view bringSubviewToFront:circle];
	[circle placeIn:view];
}

/* gone slowly, so that its answer is seen; a new one takes its place meanwhile */
static void
circle_hide(void)
{
	OIFingerCircle *old = circle;
	circle = nil;
	if (!old.superview) {
		return;
	}
	[UIView animateWithDuration:0.25 delay:0.1 options:0 animations:^{ old.alpha = 0; }
	    completion:^(BOOL finished) { [old removeFromSuperview]; }];
}

void
finger_update(void)
{
	if (!status || !fp_unlock) {
		return;
	}
	BOOL want = finger_wanted();
	if (want && match_fd < 0) {
		unsigned number = ++match_number;
		match_fd = finger_run(sensor_locked ? "MATCH RESET\n" : "MATCH\n", ^(const char *line) { match_line(number, line); });
		if (match_fd < 0) {
			given_up = YES;
			want = NO;
		}
	} else if (!want && match_fd >= 0) {
		finger_stop(match_fd);
		match_fd = -1;
		match_number++;
	}
	UIView *pad = pads_up > 0 ? pad_view() : nil, *view = pad ?: page.viewIfLoaded;
	if (want && view) {
		circle_show(view, pad != nil);
	} else {
		circle_hide();
	}
}

void
finger_screen(BOOL on)
{
	screen_on = on;
	given_up = NO;
	finger_update();
}

/* -[CSMainPageContentViewController viewWillAppear:], -viewDidDisappear:, -viewWillLayoutSubviews (CoverSheet) */
static IMP o_page_appear, o_page_gone, o_page_layout;

static void
my_page_appear(UIViewController *self, SEL _cmd, BOOL animated)
{
	((void (*)(id, SEL, BOOL))o_page_appear)(self, _cmd, animated);
	page = self;
	page_shown = YES;
	given_up = NO;
	finger_update();
}

static void
my_page_gone(UIViewController *self, SEL _cmd, BOOL animated)
{
	((void (*)(id, SEL, BOOL))o_page_gone)(self, _cmd, animated);
	if (page == self || !page) {
		page_shown = NO;
		finger_update();
	}
}

static void
my_page_layout(UIViewController *self, SEL _cmd)
{
	((void (*)(id, SEL))o_page_layout)(self, _cmd);
	if (circle.superview && circle.superview == self.viewIfLoaded) {
		[circle placeIn:self.view];
	}
}

static void
hook_lock_screen(void)
{
	static BOOL tried;
	if (tried) {
		return;
	}
	tried = YES;
	fp_is_locked = (BOOL (*)(void))dlsym(RTLD_DEFAULT, "OneiOSPasscodeIsLocked");
	fp_allowed = (BOOL (*)(void))dlsym(RTLD_DEFAULT, "OneiOSPasscodeFingerAllowed");
	fp_missed = (void (*)(BOOL))dlsym(RTLD_DEFAULT, "OneiOSPasscodeFingerMissed");
	BOOL (*unlock)(BOOL) = (BOOL (*)(BOOL))dlsym(RTLD_DEFAULT, "OneiOSPasscodeUnlockByFinger");
	Class c = objc_getClass("CSMainPageContentViewController");
	if (!fp_is_locked || !fp_allowed || !fp_missed || !unlock || !c) {
		say("finger: %s not found: off", c ? "the passcode library's functions" : "the lock screen's page");
		return;
	}
	if (!is_typed(c, "viewWillAppear:", 'v', "B") || !is_typed(c, "viewDidDisappear:", 'v', "B") ||
	    !is_typed(c, "viewWillLayoutSubviews", 'v', "")) {
		say("finger: the lock screen's page is not as expected: off");
		return;
	}
	BOOL all = replace(c, "viewWillAppear:", (IMP)my_page_appear, &o_page_appear);
	all &= replace(c, "viewDidDisappear:", (IMP)my_page_gone, &o_page_gone);
	all &= replace(c, "viewWillLayoutSubviews", (IMP)my_page_layout, &o_page_layout);
	if (all) {
		fp_unlock = unlock;     /* (what finger_update asks for) */
	}
}

static void
springboard_status(void)
{
	ask_status(^{
		say("finger: %lu finger(s) for iOS, sensor at %.3f %.3f, radius %.3f", (unsigned long)status.fingers.count, status.x,
		    status.y, status.radius);
		if (status.fingers.count) {
			hook_lock_screen();
		}
		given_up = NO;
		finger_update();
	});
}

/* ============================================= Settings ================================================================== */

static BOOL
has_passcode(void)
{
	BOOL (*set)(void) = (BOOL (*)(void))dlsym(RTLD_DEFAULT, "OneiOSPasscodeIsSet");
	return set && set();
}

@interface OIFingerAdd : UIViewController
@property (nonatomic, copy) void (^ended)(void);
@end

@implementation OIFingerAdd {
	OIFingerCircle *_circle;
	UILabel *_title, *_text;
	UIProgressView *_progress;
	UIButton *_button;
	int _fd, _most;
	BOOL _over;
}

static UILabel *
label(UIFontTextStyle style)
{
	UILabel *l = [[UILabel alloc] init];
	l.font = [UIFont preferredFontForTextStyle:style];
	l.textAlignment = NSTextAlignmentCenter;
	l.numberOfLines = 0;
	return l;
}

- (void)viewDidLoad
{
	[super viewDidLoad];
	_fd = -1;
	self.view.backgroundColor = UIColor.systemBackgroundColor;
	_title = label(UIFontTextStyleTitle1);
	_title.text = @"Add a Fingerprint";
	_text = label(UIFontTextStyleBody);
	_text.text = status.radius > 0 ? @"Place your finger on the circle, lift it and place it again."
	    : @"Place your finger on the sensor under the display, lift it and place it again.";
	_progress = [[UIProgressView alloc] initWithProgressViewStyle:UIProgressViewStyleDefault];
	_button = [UIButton buttonWithType:UIButtonTypeSystem];
	[_button setTitle:@"Cancel" forState:UIControlStateNormal];
	[_button addTarget:self action:@selector(finish) forControlEvents:UIControlEventTouchUpInside];
	UIStackView *stack = [[UIStackView alloc] initWithArrangedSubviews:@[ _title, _text, _progress, _button ]];
	stack.axis = UILayoutConstraintAxisVertical;
	stack.spacing = 20;
	stack.translatesAutoresizingMaskIntoConstraints = NO;
	[self.view addSubview:stack];
	UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
	[NSLayoutConstraint activateConstraints:@[
		[stack.topAnchor constraintEqualToAnchor:safe.topAnchor constant:48],
		[stack.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:32],
		[stack.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-32],
	]];
	_circle = [[OIFingerCircle alloc] initWithFrame:CGRectZero];
	[_circle color:UIColor.systemBlueColor fill:UIColor.secondarySystemBackgroundColor];
	[self.view addSubview:_circle];
	[NSNotificationCenter.defaultCenter addObserver:self selector:@selector(finish)
	    name:UIApplicationDidEnterBackgroundNotification object:nil];
}

- (UIInterfaceOrientationMask)supportedInterfaceOrientations { return UIInterfaceOrientationMaskPortrait; }

- (void)viewDidLayoutSubviews
{
	[super viewDidLayoutSubviews];
	[_circle placeIn:self.view];
}

- (void)viewDidAppear:(BOOL)animated
{
	[super viewDidAppear:animated];
	[_circle placeIn:self.view];
	if (_fd >= 0 || _over) {
		return;
	}
	UIApplication.sharedApplication.idleTimerDisabled = YES;
	/* (kept by its own block until the sensor is closed) */
	_fd = finger_run("ENROLL\n", ^(const char *line) { [self line:line]; });
	if (_fd < 0) {
		[self over:@"The fingerprint sensor is not available."];
	}
}

- (void)line:(const char *)line
{
	int n;
	if (!line) {
		_fd = -1;
		[self over:@"The fingerprint sensor stopped."];
	} else if (_over) {
		return;
	} else if (sscanf(line, "LEFT %d", &n) == 1 && n >= 0) {
		_most = MAX(_most, n + 1);
		[_progress setProgress:1.0f - (float)n / _most animated:YES];
		_text.text = @"Lift your finger and place it again, a little differently.";
		[_circle answer:CIRCLE_WAITS];
	} else if (sscanf(line, "PICTURE %d", &n) == 1) {
		[_circle read];
		if (n >= 2 && n <= 6) { /* AcquiredInfo: partial, insufficient, dirty, too slow, too fast */
			_text.text = @"Not read well. Place your finger again.";
		}
	} else if (strncmp(line, "ENROLLED", 8) == 0) {
		say("finger: %s", line);
		[_progress setProgress:1 animated:YES];
		[_circle answer:CIRCLE_KNOWN];
		[self over:@"This finger now unlocks iOS. After a restart, and after five misses, iOS asks for the passcode."];
	} else if (strcmp(line, "READY") != 0) {
		say("finger: add: %s", line);
		[self over:@"The fingerprint was not added."];
	}
}

- (void)over:(NSString *)text
{
	if (_over) {
		return;
	}
	_over = YES;
	_text.text = text;
	_circle.alpha = 0.3;
	[_button setTitle:@"Done" forState:UIControlStateNormal];
	UIApplication.sharedApplication.idleTimerDisabled = NO;
}

- (void)finish
{
	if (_fd >= 0) {
		finger_stop(_fd);
		_fd = -1;
	}
	_over = YES;
	UIApplication.sharedApplication.idleTimerDisabled = NO;
	[NSNotificationCenter.defaultCenter removeObserver:self];
	void (^ended)(void) = self.ended;
	self.ended = nil;
	[self dismissViewControllerAnimated:YES completion:nil];
	if (ended) {
		ended();
	}
}
@end

/* The names, by the sensor's numbers. A finger without one gets the first free "Finger N" and keeps it; those of fingers
 * that are gone go too. */
static NSDictionary<NSString *, NSString *> *
finger_names(void)
{
	NSUserDefaults *d = NSUserDefaults.standardUserDefaults;
	NSDictionary *kept = [d dictionaryForKey:NAMES];
	NSMutableDictionary *names = [NSMutableDictionary dictionary];
	for (NSNumber *finger in status.fingers) {
		id name = kept[finger.stringValue];
		if ([name isKindOfClass:NSString.class] && [name length]) {
			names[finger.stringValue] = name;
		}
	}
	for (NSNumber *finger in status.fingers) {
		for (int n = 1; !names[finger.stringValue]; n++) {
			NSString *name = [NSString stringWithFormat:@"Finger %d", n];
			if (![names.allValues containsObject:name]) {
				names[finger.stringValue] = name;
			}
		}
	}
	if (![names isEqual:kept ?: @{}]) {
		[d setObject:names forKey:NAMES];
	}
	return names;
}

static void
finger_rename(NSNumber *finger, NSString *name)
{
	name = [name stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
	if (!name.length) {
		return;
	}
	NSMutableDictionary *names = [finger_names() mutableCopy];
	names[finger.stringValue] = name.length > 40 ? [name substringToIndex:[name rangeOfComposedCharacterSequenceAtIndex:40].location] : name;
	[NSUserDefaults.standardUserDefaults setObject:names forKey:NAMES];
}

static void
settings_changed(id controller)
{
	ask_status(^{
		notify_post(CHANGED);
		reload_pane(controller);
	});
}

static void
tell(UIViewController *controller, NSString *title, NSString *text)
{
	UIAlertController *a = [UIAlertController alertControllerWithTitle:title message:text
	    preferredStyle:UIAlertControllerStyleAlert];
	[a addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleDefault handler:nil]];
	[controller presentViewController:a animated:YES completion:nil];
}

static void
row_add(UIViewController *self, SEL _cmd, id specifier)
{
	if (!has_passcode()) {
		tell(self, @"Add a Fingerprint", @"Turn on the passcode first.");
		return;
	}
	OIFingerAdd *add = [[OIFingerAdd alloc] init];
	add.modalPresentationStyle = UIModalPresentationFullScreen;
	__weak UIViewController *pane = self;
	add.ended = ^{ settings_changed(pane); };
	[self presentViewController:add animated:YES completion:nil];
}

static void
row_finger(UIViewController *self, SEL _cmd, id specifier)
{
	NSNumber *finger = ((id (*)(id, SEL, id))objc_msgSend)(specifier, sel_registerName("propertyForKey:"), @"oneiosFinger");
	NSString *name = ((id (*)(id, SEL))objc_msgSend)(specifier, sel_registerName("name"));
	if (![finger isKindOfClass:NSNumber.class]) {
		return;
	}
	UIAlertController *a = [UIAlertController alertControllerWithTitle:name
	    message:@"A deleted finger will no longer unlock iOS. One UI's fingerprints stay as they are."
	    preferredStyle:UIAlertControllerStyleAlert];
	__weak UIViewController *pane = self;
	__weak UIAlertController *alert = a;
	[a addTextFieldWithConfigurationHandler:^(UITextField *field) {
		field.text = name;
		field.placeholder = @"Name";
		field.clearButtonMode = UITextFieldViewModeWhileEditing;
	}];
	[a addAction:[UIAlertAction actionWithTitle:@"Save Name" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
		finger_rename(finger, alert.textFields.firstObject.text);
		reload_pane(pane);
	}]];
	[a addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:nil]];
	[a addAction:[UIAlertAction actionWithTitle:@"Delete Fingerprint" style:UIAlertActionStyleDestructive
	    handler:^(UIAlertAction *action) {
		char request[32];
		snprintf(request, sizeof(request), "REMOVE %d\n", finger.intValue);
		__block BOOL removed = NO;
		int fd = finger_run(request, ^(const char *line) {
			if (line) {
				removed |= strcmp(line, "OK") == 0;
				if (strcmp(line, "READY") != 0) {
					say("finger: delete: %s", line);
				}
				return;
			}
			if (!removed && pane) {
				tell(pane, name, @"The fingerprint was not deleted.");
			}
			settings_changed(pane);
		});
		if (fd < 0 && pane) {
			tell(pane, name, @"The fingerprint sensor is not available.");
		}
	}]];
	[self presentViewController:a animated:YES completion:nil];
}

static id
button_row(id target, NSString *name, SEL action)
{
	Class S = objc_getClass("PSSpecifier");
	id s = ((id (*)(id, SEL, id, id, SEL, SEL, Class, long long, Class))objc_msgSend)(S,
	    sel_registerName("preferenceSpecifierNamed:target:set:get:detail:cell:edit:"), name, target, NULL, NULL, Nil,
	    13 /* PSButtonCell */, Nil);
	((void (*)(id, SEL, SEL))objc_msgSend)(s, sel_registerName("setButtonAction:"), action);
	return s;
}

/* -[PABSPearlPasscodeController specifiers]: Apple's rows (none before the passcode was typed), then ours */
static IMP o_specifiers;

static id
my_specifiers(id self, SEL _cmd)
{
	NSArray *rows = ((id (*)(id, SEL))o_specifiers)(self, _cmd);
	Ivar kept = class_getInstanceVariable([self class], "_specifiers");
	if (!status || !rows.count || !kept) {
		return rows;
	}
	SEL identifier = sel_registerName("identifier");
	for (id s in rows) {
		if ([((id (*)(id, SEL))objc_msgSend)(s, identifier) isEqual:@"ONEIOS_FINGERS"]) {
			return rows;    /* the list it kept */
		}
	}
	id group = ((id (*)(id, SEL, id, id))objc_msgSend)(objc_getClass("PSSpecifier"),
	    sel_registerName("groupSpecifierWithID:name:"), @"ONEIOS_FINGERS", @"Fingerprints");
	SEL set = sel_registerName("setProperty:forKey:");
	((void (*)(id, SEL, id, id))objc_msgSend)(group, set,
	    @"The phone's fingerprint sensor unlocks the lock screen. It is not used in apps.", @"footerText");
	NSMutableArray *all = [rows mutableCopy];
	[all addObject:group];
	NSDictionary *names = finger_names();
	for (NSNumber *finger in status.fingers) {
		id s = button_row(self, names[finger.stringValue], sel_registerName("oneios_finger:"));
		((void (*)(id, SEL, id, id))objc_msgSend)(s, set, finger, @"oneiosFinger");
		[all addObject:s];
	}
	if (status.fingers.count < FINGERS_MOST) {
		[all addObject:button_row(self, @"Add a Fingerprint", sel_registerName("oneios_fingerAdd:"))];
	}
	object_setIvar(self, kept, all);
	return all;
}

static void
hook_pane(void)
{
	static BOOL hooked;
	Class c = objc_getClass("PABSPearlPasscodeController"), s = objc_getClass("PSSpecifier");
	if (hooked || !status || !c || !s) {
		return;
	}
	hooked = YES;
	if (![s respondsToSelector:sel_registerName("groupSpecifierWithID:name:")] ||
	    ![s respondsToSelector:sel_registerName("preferenceSpecifierNamed:target:set:get:detail:cell:edit:")] ||
	    ![s instancesRespondToSelector:sel_registerName("setButtonAction:")]) {
		say("finger: PSSpecifier is not as expected: no Fingerprints group");
		return;
	}
	class_addMethod(c, sel_registerName("oneios_finger:"), (IMP)row_finger, "v@:@");
	class_addMethod(c, sel_registerName("oneios_fingerAdd:"), (IMP)row_add, "v@:@");
	if (is_typed(c, "specifiers", '@', "") && replace(c, "specifiers", (IMP)my_specifiers, &o_specifiers)) {
		say("finger: Fingerprints group in Face ID & Passcode, %lu finger(s)", (unsigned long)status.fingers.count);
	}
}

static void
finger_image_added(const struct mach_header *header, intptr_t slide)
{
	/* (after dyld's own lock is free: the pane's framework comes late) */
	if (objc_getClass("PABSPearlPasscodeController")) {
		static dispatch_once_t once;
		dispatch_once(&once, ^{ dispatch_async(dispatch_get_main_queue(), ^{ hook_pane(); }); });
	}
}

extern void _dyld_register_func_for_add_image(void (*func)(const struct mach_header *header, intptr_t slide));

void
finger_start(BOOL springboard)
{
	if (springboard) {
		int token;
		int fd = open(DEVICE, O_RDWR | O_CLOEXEC);
		if (fd < 0) {
			return;         /* off for this whole session */
		}
		close(fd);
		notify_register_dispatch(CHANGED, &token, dispatch_get_main_queue(), ^(int t) { springboard_status(); });
		springboard_status();
	} else {
		ask_status(^{
			hook_pane();
			_dyld_register_func_for_add_image(finger_image_added);
		});
	}
}
