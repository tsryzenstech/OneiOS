// SPDX-License-Identifier: APSL-2.0
// Adapted from ios-hyper components/faceid/faceunlockd.m (e4de8063c198cef4b664f298fb3487a9525d21e3).
/*
 * faceunlockd, built into the system (components/faceid, 2026-11-26): the face engine of the lock screen's Face ID and
 * of Settings' Face ID enrolment. iOS 16.5's Enable Face ID 1.0 (com.ioshyper.faceid) engine, unchanged in what it does,
 * ported to iOS 27.0 (24A437); its development updates over the network are gone (no network code at all).
 *
 * A root daemon (launchd job com.ioshyper.faceunlockd, /hakios/bin/faceunlockd). It owns the front camera only while asked
 * to: SpringBoard (libhakios-faceid) asks for a SCAN when the screen comes on with the phone locked; Settings' Face ID
 * pane (libhakios-faceid) asks for an ENROLL. Nothing else may ask: requests come over a UNIX socket (sandboxed apps
 * cannot reach /var/run), and the asking process must be SpringBoard or Settings (its executable path, from the
 * socket's peer pid). It never unlocks anything itself: it answers MATCH / NOMATCH, and SpringBoard's library hands a
 * MATCH to the passcode (libhakios-passcode's EnablePasscodeUnlockByFace, which refuses until the passcode was typed
 * once since SpringBoard started). No face data leaves this process: the prints stay in STORE_PATH (0600, root).
 *
 * The engine: upright BGRA frames of iKernel's front camera through AVFoundation -> Vision face rectangles on the CPU
 * -> Apple's private faceprint (VNCreateFaceprintRequest, revision 3737841667 set with -setRevision:error:) -> 128
 * floats -> cosine against the enrolled ones. There is no depth, no liveness and no attention check: a good photo or
 * video of the enrolled face can match. The passcode stays the only strong secret.
 *
 * The camera (read in 24C69's CMCapture): cameracaptured takes a client that is neither an app nor an XPC service as
 * permanently in the background, and interrupts its session, unless it has the entitlement
 * com.apple.private.avfoundation.capture.nonstandard-client.allow AND its signing identifier is in a fixed list. The
 * daemon is therefore signed as com.apple.pearloid, one of that list which this system does not ship.
 *
 * iOS 27 (read in 24A437's Vision, 2026-11-26):
 *  - +[VNCreateFaceprintRequest privateRevisionsSet] = 3737841666, 3737841667, 3737841669, 3737841670 (0xDECAF002..):
 *    16.5's 3737841667 is still there and is asked for first (prints of two revisions do not compare); the store keeps
 *    the revision its prints were made with.
 *  - Vision's CPU face models: 24C69 has the faceprint's nets without their CPU weights (only the Neural Engine's
 *    *.H18.espresso.hwx). macOS 27.3 ships the weights of the same nets (facerec_fp3.1.3b_fa1.3.espresso.weights_nonane):
 *    `oneios-tool phone ikernel update --face-model` copies them from the owner's Mac; they are never packaged.
 *    The face detectors anodv4 / anodv5 are whole in 27's IPSW. Should the
 *    default detector fail all the same, the legacy FaceCore one (VNDetectFaceRectanglesRequest's private revision
 *    "LegacyFaceCore", libfaceCore, no model files) is used.
 *  - once per boot a child ("faceunlockd selftest") tries the detector and the faceprint on a blank picture and says
 *    what works ("faceunlockd: selftest: ..."); a crash there does not take the daemon down.
 * Vision's CoreImage needs the Metal device: "faceunlockd" in HakiosMetalCA.m's HM_SHOWN (16.5: metal-apps).
 *
 * Protocol (one text line each way, then more lines for ENROLL):
 *   SCAN <ms>   -> MATCH <score> | NOMATCH <best score> | NOFACE | NOTENROLLED | ERROR <why>
 *   ENROLL      -> PROGRESS <prints> <most> <enough> <yaw> <pitch> (each print taken) ... until the client sends a struct
 *                  picture_head with FINISH_MAGIC, then ENROLLED <N> | ERROR <why>. One ENROLL is both of Apple's scans
 *   ENROLL ... FACES  also FACE <found> <yaw> <pitch> <roll> <width> <direction> for every frame (Apple's screen);
 *                  direction: turn.h's 0..15, or -1
 *   ENROLL ... FRAMES the pictures come from the client: iOS gives the front camera to one process at a time, and Apple's
 *                  enrolment screen holds it for its preview. For each one the daemon sends FRAME and the client answers
 *                  with struct picture_head and its rows (BGRA, upright); a size of 0 = no picture
 *   RESET       -> OK
 *   STATUS      -> STATUS <enrolled prints> <threshold>
 * A client that closes its end cancels a SCAN or ENROLL (the camera goes down at once, and nothing is kept).
 *
 * Store: /private/var/mobile/Library/Preferences/org.oneios.faceunlock.plist { prints: [data 128 x float32], threshold: number,
 * revision: number }, mode 0600, owner root (16.5's name: /private/var is kept across boots, var_flash=ufs).
 * threshold: 0.90. Different people gave 0.83 at worst on a Mac (do_enroll has the numbers; a small sample, no relatives). A
 * photo of the enrolled face still matches.
 * Log lines: /dev/console ("faceunlockd: ...").
 */
#import <objc/message.h>
#import <objc/runtime.h>
#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreVideo/CoreVideo.h>
#import <Vision/Vision.h>
#import <AVFoundation/AVFoundation.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <mach/mach_time.h>
#include <mach-o/dyld.h>
#include <unistd.h>
#include "turn.h"

#ifndef SOCKET_PATH     /* (a host test builds with its own paths) */
#define SOCKET_PATH     "/var/run/org.oneios.faceunlockd.sock"
#define STORE_PATH      "/private/var/mobile/Library/Preferences/org.oneios.faceunlock.plist"
#endif
#define SELFTEST_MARK   "/var/run/org.oneios.faceunlockd.selftest"
#ifndef GESTALT_CACHE
#define GESTALT_CACHE   "/private/var/containers/Shared/SystemGroup/systemgroup.com.apple.mobilegestaltcache/Library/Caches/com.apple.MobileGestalt.plist"
#endif
#define PEARL_CACHE_KEY "8olRm6C1xqr7AJGpLRnpSw" /* MGCopyAnswer("PearlIDCapability") */
#define PRINT_FLOATS    128
#define DEFAULT_THRESH  0.90
#define WANT_REVISION   3737841667UL    /* 16.5's faceprint (VNCreateFaceprintRequest private revision 0xDECAF003) */

int proc_pidpath(int pid, void *buffer, uint32_t buffersize);
#ifndef LOCAL_PEERPID
#define LOCAL_PEERPID   0x002
#endif
#ifndef SOL_LOCAL
#define SOL_LOCAL       0
#endif

static void
say(const char *fmt, ...)
{
	char line[400];
	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf(line, sizeof(line) - 1, fmt, ap);
	va_end(ap);
	if (n < 0) {
		return;
	}
	n = n > (int)sizeof(line) - 2 ? (int)sizeof(line) - 2 : n;
	line[n++] = '\n';
	/* launchd captures stderr in the daemon's persistent log. */
	(void)write(STDERR_FILENO, "faceunlockd: ", 13);
	(void)write(STDERR_FILENO, line, (size_t)n);
	static int console = -2;
	if (console == -2) {
		console = open("/dev/console", O_WRONLY | O_NOCTTY | O_NONBLOCK);
	}
	if (console >= 0) {
		write(console, "faceunlockd: ", 13);
		write(console, line, (size_t)n);
	}
}

static double
ms_since(uint64_t t)
{
	static mach_timebase_info_data_t tb;
	if (tb.denom == 0) {
		mach_timebase_info(&tb);
	}
	return (double)(mach_absolute_time() - t) * tb.numer / tb.denom / 1e6;
}

/* an NSError in one short line (its domain, code and text) */
static const char *
err_text(NSError *e, char *buf, size_t size)
{
	if (e == nil) {
		snprintf(buf, size, "no error object");
	} else {
		snprintf(buf, size, "%s %ld: %s", e.domain.UTF8String ?: "?", (long)e.code, e.localizedDescription.UTF8String ?: "?");
	}
	return buf;
}

// AVFoundation delivers oriented BGRA frames from the native iKernel front camera.
static CVPixelBufferRef visionFrame;
/* a grey picture, for the tests before the camera starts */
static CVPixelBufferRef grey_picture(void)
{
    CVPixelBufferRef blank = NULL;
    if (CVPixelBufferCreate(NULL, 384, 512, kCVPixelFormatType_32BGRA, NULL, &blank) != kCVReturnSuccess) return NULL;
    CVPixelBufferLockBaseAddress(blank, 0);
    memset(CVPixelBufferGetBaseAddress(blank), 128, CVPixelBufferGetDataSize(blank));
    CVPixelBufferUnlockBaseAddress(blank, 0);
    return blank;
}

@interface OIFaceCapture : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate>
@property(nonatomic,strong) AVCaptureSession *session;
@property(nonatomic,strong) NSMutableArray *observers;
@property(nonatomic,strong) NSCondition *condition;
@property(nonatomic) CVPixelBufferRef latest;
@property(nonatomic) uint64_t sequence;
@end
@implementation OIFaceCapture
- (void)captureOutput:(AVCaptureOutput *)output didOutputSampleBuffer:(CMSampleBufferRef)sample fromConnection:(AVCaptureConnection *)connection
{
    CVPixelBufferRef frame = CMSampleBufferGetImageBuffer(sample);
    if (!frame) return;
    [self.condition lock];
    if (_latest) CVPixelBufferRelease(_latest);
    _latest = CVPixelBufferRetain(frame);
    ++_sequence;
    [self.condition signal];
    [self.condition unlock];
}
- (void)dealloc { if (_latest) CVPixelBufferRelease(_latest); }
@end

/* ---- Vision ------------------------------------------------------------------------------------------------------- */

/* a request's private revisions, newest first (+privateRevisionsSet, else +supportedPrivateRevisions) */
static NSArray *
private_revisions(Class c)
{
	NSMutableArray *a = [NSMutableArray array];
	static const char *const names[] = { "privateRevisionsSet", "supportedPrivateRevisions" };
	for (size_t k = 0; k < sizeof(names) / sizeof(names[0]); k++) {
		SEL s = sel_registerName(names[k]);
		id set = [c respondsToSelector:s] ? ((id (*)(id, SEL))objc_msgSend)(c, s) : nil;
		if ([set isKindOfClass:NSIndexSet.class]) {
			[(NSIndexSet *)set enumerateIndexesWithOptions:NSEnumerationReverse usingBlock:^(NSUInteger i, BOOL *stop) {
				if (![a containsObject:@(i)]) {
					[a addObject:@(i)];
				}
			}];
		}
	}
	return a;
}

static NSString *
revision_name(Class c, NSUInteger rev)
{
	SEL s = sel_registerName("descriptionForPrivateRevision:");
	id d = nil;
	@try {
		d = [c respondsToSelector:s] ? ((id (*)(id, SEL, NSUInteger))objc_msgSend)(c, s, rev) : nil;
	} @catch (NSException *e) {
		d = nil;
	}
	return [d isKindOfClass:NSString.class] ? d : @"?";
}

static BOOL
set_revision(VNRequest *rq, NSUInteger rev, NSError *__autoreleasing *e)
{
	SEL s = sel_registerName("setRevision:error:");
	@try {
		return [rq respondsToSelector:s] &&
		    ((BOOL (*)(id, SEL, NSUInteger, NSError *__autoreleasing *))objc_msgSend)(rq, s, rev, e);
	} @catch (NSException *x) {
		return NO;
	}
}

/* the face detector: 0 = Vision's default; else the private revision (the legacy FaceCore one) */
static NSUInteger detector_rev;
static BOOL detector_fixed;

static NSUInteger
legacy_detector(void)
{
	static NSUInteger found;
	static BOOL looked;
	if (!looked) {
		looked = YES;
		Class c = VNDetectFaceRectanglesRequest.class;
		for (NSNumber *r in private_revisions(c)) {
			if ([revision_name(c, r.unsignedIntegerValue) rangeOfString:@"FaceCore"].location != NSNotFound) {
				found = r.unsignedIntegerValue;
				break;
			}
		}
		say("vision: the legacy FaceCore face detector is %s%lu", found ? "revision " : "not there ", (unsigned long)found);
	}
	return found;
}

static VNDetectFaceRectanglesRequest *
detector_request(NSUInteger rev)
{
	VNDetectFaceRectanglesRequest *rq = [[VNDetectFaceRectanglesRequest alloc] init];
	rq.usesCPUOnly = YES;
	NSError *e = nil;
	if (rev && !set_revision(rq, rev, &e)) {
		return nil;
	}
	return rq;
}

/* the faces of a picture, or nil with *why set when the detector itself failed (not: no face) */
static NSArray *
detect(CVPixelBufferRef pb, NSUInteger rev, NSError *__autoreleasing *why)
{
	VNDetectFaceRectanglesRequest *rq = detector_request(rev);
	if (rq == nil) {
		return nil;
	}
	VNImageRequestHandler *hd = [[VNImageRequestHandler alloc] initWithCVPixelBuffer:pb orientation:kCGImagePropertyOrientationUp
	    options:@{}];
	NSError *e = nil;
	BOOL ok = NO;
	@try {
		ok = [hd performRequests:@[ rq ] error:&e];
	} @catch (NSException *x) {
		ok = NO;
	}
	if (!ok) {
		if (why) {
			*why = e;
		}
		return nil;
	}
	return rq.results ?: @[];
}

static VNFaceObservation *
find_face(CVPixelBufferRef pb)
{
	VNFaceObservation *face = nil;
	@autoreleasepool {
		NSError *e = nil;
		NSArray *faces = detect(pb, detector_rev, &e);
		if (faces == nil && !detector_fixed) {
			/* (24A437's default detector has no CPU model here: the legacy one, once and for all) */
			char b[240];
			NSUInteger legacy = legacy_detector();
			say("vision: face detector %lu failed (%s)%s", (unsigned long)detector_rev, err_text(e, b, sizeof(b)),
			    legacy && detector_rev != legacy ? ": the legacy FaceCore one from now on" : "");
			detector_fixed = YES;
			if (legacy && detector_rev != legacy) {
				detector_rev = legacy;
				faces = detect(pb, detector_rev, NULL);
			}
		} else if (faces != nil && !detector_fixed) {
			detector_fixed = YES;
			say("vision: face detector %lu works", (unsigned long)detector_rev);
		}
		/* the biggest face: the one holding the phone */
		for (VNFaceObservation *f in faces) {
			if (!face || f.boundingBox.size.width * f.boundingBox.size.height >
			    face.boundingBox.size.width * face.boundingBox.size.height) {
				face = f;
			}
		}
	}
	return face;
}

/* the faceprint's request: WANT_REVISION first, then the others newest first; the revision it was made for */
static NSUInteger fp_revision;

static VNImageBasedRequest *
faceprint_request(void)
{
	static NSArray *cands;
	Class C = NSClassFromString(@"VNCreateFaceprintRequest");
	if (!C) {
		return nil;
	}
	if (!cands) {
		NSMutableArray *a = [NSMutableArray arrayWithObject:@(WANT_REVISION)];
		for (NSNumber *r in private_revisions(C)) {
			if (r.unsignedIntegerValue != WANT_REVISION) {
				[a addObject:r];
			}
		}
		cands = a;
	}
	for (NSNumber *r in cands) {
		VNImageBasedRequest *rq = [[C alloc] init];
		NSError *se = nil;
		if (set_revision(rq, r.unsignedIntegerValue, &se)) {
			if (fp_revision != r.unsignedIntegerValue) {
				fp_revision = r.unsignedIntegerValue;
				say("faceprint revision %lu (%s)", (unsigned long)fp_revision, revision_name(C, fp_revision).UTF8String);
			}
			rq.usesCPUOnly = YES;
			return rq;
		}
	}
	return nil;
}

/* 128 float32, unit length (so the dot product is the cosine), or nil (*why: Vision's error, if it gave one) */
static NSData *
faceprint(CVPixelBufferRef pb, VNFaceObservation *face, NSError *__autoreleasing *why)
{
	NSData *out = nil;
	/* Callers own the per-request autorelease pool. An inner pool would drain
	 * the NSError written through the autoreleasing out parameter before the
	 * caller can retain it. */
	{
		VNImageBasedRequest *rq = faceprint_request();
		if (!rq) {
			return nil;
		}
		@try {
			[rq setValue:@[ face ] forKey:@"inputFaceObservations"];
			VNImageRequestHandler *hd = [[VNImageRequestHandler alloc] initWithCVPixelBuffer:pb
			    orientation:kCGImagePropertyOrientationUp options:@{}];
			NSError *e = nil;
			if (![hd performRequests:@[ rq ] error:&e]) {
				if (why) {
					*why = e;
				}
				return nil;
			}
			id r = rq.results.firstObject, fp = nil;
			if ([r respondsToSelector:@selector(faceprint)]) {
				fp = [r performSelector:@selector(faceprint)];
			}
			if (!fp || ![fp respondsToSelector:@selector(descriptorData)]) {
				return nil;
			}
			NSData *d = [fp valueForKey:@"descriptorData"];
			NSUInteger count = [[fp valueForKey:@"elementCount"] unsignedIntegerValue];
			if (count != PRINT_FLOATS || ![d isKindOfClass:NSData.class] || d.length != count * sizeof(float)) {
				say("faceprint of %lu values, %lu bytes: not the expected %d floats", (unsigned long)count,
				    (unsigned long)d.length, PRINT_FLOATS);
				return nil;
			}
			float v[PRINT_FLOATS];
			memcpy(v, d.bytes, sizeof(v));
			double n2 = 0;
			for (int i = 0; i < PRINT_FLOATS; i++) {
				n2 += (double)v[i] * v[i];
			}
			if (!(n2 > 0)) {
				return nil;
			}
			float inv = (float)(1 / sqrt(n2));
			for (int i = 0; i < PRINT_FLOATS; i++) {
				v[i] *= inv;
			}
			out = [NSData dataWithBytes:v length:sizeof(v)];
		} @catch (NSException *x) {
			say("faceprint threw: %s", x.reason.UTF8String ?: "?");
			out = nil;
		}
	}
	return out;
}

/*
 * Whether Vision can make a faceprint at all, from a grey picture and an invented face, before the camera starts.
 * 24C69 has the faceprint's nets for the Neural Engine only: without the CPU weights (oneios-tool phone ikernel update
 * --face-model) every print fails, and an enrolment would run only to say "not enough head angles".
 * A failure is not remembered: the model may be installed under a running daemon.
 */
static BOOL
faceprint_works(void)
{
	static BOOL works;
	if (works) {
		return YES;
	}
	@autoreleasepool {
		CVPixelBufferRef pb = grey_picture();
		VNFaceObservation *fake = [VNFaceObservation observationWithBoundingBox:CGRectMake(0.25, 0.3, 0.5, 0.4)];
		NSError *e = nil;
		/* (no print and no error: a blank picture may give none, so only an error counts) */
		works = pb && (faceprint(pb, fake, &e) != nil || e == nil);
		if (!works) {
			char b[240];
			say("faceprint: Vision cannot make one here (%s): is the CPU model installed?", err_text(e, b, sizeof(b)));
		}
		if (pb) {
			CVPixelBufferRelease(pb);
		}
	}
	return works;
}

static double
cosine(NSData *a, NSData *b)
{
	const float *x = a.bytes, *y = b.bytes;
	double s = 0;
	for (int i = 0; i < PRINT_FLOATS; i++) {
		s += (double)x[i] * y[i];
	}
	return s;
}

/* ---- the store: root's own file, 0600, written in one piece -------------------------------------------------------- */

static NSMutableArray *prints;
static double threshold = DEFAULT_THRESH;
static NSUInteger store_revision;       /* the faceprint revision the prints were made with (0: unknown, 16.5's file) */

static void
load_store(void)
{
	NSData *data = [NSData dataWithContentsOfFile:@STORE_PATH];
	id d = data.length ? [NSPropertyListSerialization propertyListWithData:data options:0 format:NULL error:NULL] : nil;
	prints = [NSMutableArray array];
	if (![d isKindOfClass:NSDictionary.class]) {
		d = @{};
	}
	id list = d[@"prints"];
	for (id p in [list isKindOfClass:NSArray.class] ? list : @[]) {
		if ([p isKindOfClass:NSData.class] && [p length] == PRINT_FLOATS * sizeof(float)) {
			[prints addObject:p];
		}
	}
	threshold = [d[@"threshold"] isKindOfClass:NSNumber.class] ? [d[@"threshold"] doubleValue] : DEFAULT_THRESH;
	if (threshold < 0.5 || threshold > 0.999) {
		threshold = DEFAULT_THRESH;
	}
	store_revision = [d[@"revision"] isKindOfClass:NSNumber.class] ? [d[@"revision"] unsignedIntegerValue] : 0;
	struct stat st;
	if (stat(STORE_PATH, &st) == 0 && (st.st_mode & 0777) != 0600) {
		chmod(STORE_PATH, 0600);        /* (a file of 16.5's tweak could be 0644 for a moment) */
	}
}

static BOOL
save_store(void)
{
	NSMutableDictionary *d = [@{ @"prints": prints, @"threshold": @(threshold) } mutableCopy];
	if (fp_revision) {
		d[@"revision"] = @(fp_revision);
	}
	NSData *data = [NSPropertyListSerialization dataWithPropertyList:d format:NSPropertyListBinaryFormat_v1_0 options:0 error:NULL];
	const char *tmp = STORE_PATH ".new";
	unlink(tmp);
	int fd = data ? open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0600) : -1;
	BOOL ok = NO;
	if (fd >= 0) {
		ok = fchmod(fd, 0600) == 0 && write(fd, data.bytes, data.length) == (ssize_t)data.length && fsync(fd) == 0;
		close(fd);
		ok = ok && rename(tmp, STORE_PATH) == 0;
	}
	if (!ok) {
		say("the store cannot be written: %s", strerror(errno));
		unlink(tmp);
	} else {
		store_revision = fp_revision;
	}
	return ok;
}

/* the prints usable with this Vision: made with the revision it gives now (16.5's file has none: taken as 3737841667) */
static BOOL
prints_usable(void)
{
	NSUInteger made = store_revision ? store_revision : WANT_REVISION;
	if (prints.count && fp_revision && made != fp_revision) {
		static BOOL said;
		if (!said) {
			said = YES;
			say("the faces were enrolled with faceprint revision %lu, this Vision gives %lu: set up Face ID again",
			    (unsigned long)made, (unsigned long)fp_revision);
		}
		return NO;
	}
	return prints.count > 0;
}

// The single request worker owns the session and waits for new frames off the UI thread.
struct camera { void *capture; uint64_t sequence; int frames; int client; BOOL finish, gone; };

/* ENROLL ... FRAMES: one picture asked of the client (faceid.m sends the same head). */
struct picture_head { uint32_t magic, width, height, stride; };
#define PICTURE_MAGIC   0x5246494fu     /* "OIFR" */
#define FINISH_MAGIC    0x4e46494fu     /* "OIFN", in place of a picture: the enrolment is done, keep its prints */
#define PICTURE_WAIT    8000            /* ms: the first one also waits for the sensor */

static BOOL
read_all(int s, uint8_t *to, size_t left)
{
	while (left) {
		struct pollfd p = { .fd = s, .events = POLLIN };
		if (poll(&p, 1, PICTURE_WAIT) <= 0) {
			return NO;
		}
		ssize_t r = recv(s, to, left, 0);
		if (r < 0 && errno == EINTR) {
			continue;
		}
		if (r <= 0) {
			return NO;
		}
		to += r;
		left -= (size_t)r;
	}
	return YES;
}

static BOOL
client_frame(struct camera *c)
{
	struct picture_head h;
	if (send(c->client, "FRAME\n", 6, 0) != 6 || !read_all(c->client, (uint8_t *)&h, sizeof(h))) {
		c->gone = YES;
		return NO;
	}
	if (h.magic == FINISH_MAGIC) {
		c->finish = YES;
		return NO;
	}
	if (h.magic != PICTURE_MAGIC || h.width < 64 || h.width > 1280 || h.height < 64 || h.height > 1280 ||
	    h.stride != h.width * 4) {
		say("camera: no picture from the enrolment screen (%u x %u)", h.width, h.height);
		return NO;
	}
	CVPixelBufferRef pb = NULL;
	NSDictionary *attrs = @{ (id)kCVPixelBufferIOSurfacePropertiesKey: @{} };
	if (CVPixelBufferCreate(NULL, h.width, h.height, kCVPixelFormatType_32BGRA, (__bridge CFDictionaryRef)attrs, &pb) !=
	    kCVReturnSuccess) {
		return NO;
	}
	CVPixelBufferLockBaseAddress(pb, 0);
	uint8_t *base = CVPixelBufferGetBaseAddress(pb);
	size_t stride = CVPixelBufferGetBytesPerRow(pb);
	BOOL ok = base != NULL;
	for (uint32_t y = 0; ok && y < h.height; y++) {
		ok = read_all(c->client, base + y * stride, h.stride);
	}
	CVPixelBufferUnlockBaseAddress(pb, 0);
	if (!ok) {
		CVPixelBufferRelease(pb);
		c->gone = YES;
		return NO;
	}
	if (visionFrame) {
		CVPixelBufferRelease(visionFrame);
	}
	visionFrame = pb;
	if (!c->frames++) {
		say("camera: pictures from the enrolment screen, %u x %u", h.width, h.height);
	}
	return YES;
}

static void camera_close(struct camera *c)
{
    if (visionFrame) { CVPixelBufferRelease(visionFrame); visionFrame = NULL; }
    if (!c->capture) return;
    OIFaceCapture *capture = (__bridge_transfer OIFaceCapture *)c->capture;
    for (id observer in capture.observers) [NSNotificationCenter.defaultCenter removeObserver:observer];
    [capture.session stopRunning];
    c->capture = NULL;
}
static BOOL camera_open(struct camera *c)
{
    memset(c, 0, sizeof(*c));
    c->client = -1;
    AVCaptureDevice *device = nil;
    for (AVCaptureDevice *candidate in [AVCaptureDevice devicesWithMediaType:AVMediaTypeVideo]) {
        if (candidate.position == AVCaptureDevicePositionFront) { device = candidate; break; }
    }
    if (!device) return NO;
    NSError *error = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:&error];
    AVCaptureVideoDataOutput *output = [AVCaptureVideoDataOutput new];
    output.alwaysDiscardsLateVideoFrames = YES;
    output.videoSettings = @{(id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA)};
    AVCaptureSession *session = [AVCaptureSession new];
    if (!input || ![session canAddInput:input] || ![session canAddOutput:output]) return NO;
    if ([session canSetSessionPreset:AVCaptureSessionPreset640x480]) session.sessionPreset = AVCaptureSessionPreset640x480;
    [session addInput:input];
    [session addOutput:output];
    OIFaceCapture *capture = [OIFaceCapture new];
    capture.condition = [NSCondition new];
    capture.session = session;
    capture.observers = [NSMutableArray array];
    /* A refused or preempted camera otherwise looks like "no frames": say which it was. */
    for (NSNotificationName name in @[AVCaptureSessionRuntimeErrorNotification, AVCaptureSessionWasInterruptedNotification]) {
        [capture.observers addObject:[NSNotificationCenter.defaultCenter addObserverForName:name object:session queue:nil
            usingBlock:^(NSNotification *note) {
                NSError *why = note.userInfo[AVCaptureSessionErrorKey];
                char b[240];
                if (why) say("camera: %s", err_text(why, b, sizeof(b)));
                else say("camera: interrupted, reason %ld", [note.userInfo[@"AVCaptureSessionInterruptionReasonKey"] longValue]);
            }]];
    }
    [output setSampleBufferDelegate:capture queue:dispatch_queue_create("org.oneios.face.capture", DISPATCH_QUEUE_SERIAL)];
    AVCaptureConnection *connection = [output connectionWithMediaType:AVMediaTypeVideo];
    if (connection.isVideoOrientationSupported) connection.videoOrientation = AVCaptureVideoOrientationPortrait;
    if (connection.isVideoMirroringSupported) { connection.automaticallyAdjustsVideoMirroring = NO; connection.videoMirrored = NO; }
    c->capture = (__bridge_retained void *)capture;
    [session startRunning];
    if (session.isRunning) return YES;
    say("camera: the session did not start");
    camera_close(c);
    return NO;
}
static BOOL camera_frame(struct camera *c)
{
    if (c->client >= 0) return client_frame(c);
    OIFaceCapture *capture = (__bridge OIFaceCapture *)c->capture;
    [capture.condition lock];
    /* the first frame also waits for the sensor to start */
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:c->sequence ? 2 : 4];
    while (capture.sequence == c->sequence && [capture.condition waitUntilDate:deadline]) {}
    BOOL received = capture.latest && capture.sequence != c->sequence;
    if (received) {
        if (visionFrame) CVPixelBufferRelease(visionFrame);
        visionFrame = CVPixelBufferRetain(capture.latest);
        c->sequence = capture.sequence;
        ++c->frames;
    }
    [capture.condition unlock];
    return received;
}

/* ---- the client ---------------------------------------------------------------------------------------------------------- */

static BOOL
client_gone(int s)
{
	struct pollfd p = { .fd = s, .events = POLLIN };
	if (poll(&p, 1, 0) <= 0) {
		return NO;
	}
	char ch;
	ssize_t r = recv(s, &ch, 1, MSG_PEEK | MSG_DONTWAIT);
	return r == 0 || (p.revents & (POLLHUP | POLLERR));
}

/* FINISH from a client that sends no pictures */
static BOOL
client_finished(int s)
{
	struct pollfd p = { .fd = s, .events = POLLIN };
	struct picture_head h;
	return poll(&p, 1, 0) > 0 && read_all(s, (uint8_t *)&h, sizeof(h)) && h.magic == FINISH_MAGIC;
}

static BOOL
reply(int s, const char *fmt, ...)
{
	char line[200];
	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf(line, sizeof(line) - 1, fmt, ap);
	va_end(ap);
	if (n < 0) {
		return NO;
	}
	n = n > (int)sizeof(line) - 2 ? (int)sizeof(line) - 2 : n;
	line[n++] = '\n';
	return send(s, line, (size_t)n, 0) == n;
}

/*
 * A dark picture made readable before Vision looks at it: the brightest hundredth of it brought up to LIGHT_GOAL. Measured
 * on a Mac with this detector and this faceprint (27 upright pictures, 480 x 640): at a fiftieth of the light the face was
 * found in 12 pictures and matched itself in none; lifted it was found in 26 and matched in 24, and the nearest other
 * person stayed at 0.78 (threshold 0.90). *top is the brightest hundredth, 0..255. The caller releases the answer: the
 * picture itself, or a copy (the camera's own buffer is not ours to write to).
 */
#define LIGHT_GOAL      200
#define LIGHT_MOST      32.0    /* times; above this there is only noise */

static CVPixelBufferRef
readable_picture(CVPixelBufferRef pb, int *top)
{
	*top = 255;
	if (!pb || CVPixelBufferGetPixelFormatType(pb) != kCVPixelFormatType_32BGRA ||
	    CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
		return pb ? CVPixelBufferRetain(pb) : NULL;
	}
	size_t w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb), stride = CVPixelBufferGetBytesPerRow(pb);
	const uint8_t *from = CVPixelBufferGetBaseAddress(pb);
	uint32_t count[256] = { 0 }, all = 0, over = 0;
	for (size_t y = 4; from && y < h; y += 8) {
		for (size_t x = 4; x < w; x += 8) {
			count[from[y * stride + x * 4 + 1]]++;
			all++;
		}
	}
	int v = 255;
	while (v > 0 && (over += count[v]) <= all / 100) {
		v--;
	}
	*top = v;
	double gain = v > 0 ? (double)LIGHT_GOAL / v : 1;
	CVPixelBufferRef out = NULL;
	if (gain > 1.5) {
		NSDictionary *attrs = @{ (id)kCVPixelBufferIOSurfacePropertiesKey: @{} };
		CVPixelBufferCreate(NULL, w, h, kCVPixelFormatType_32BGRA, (__bridge CFDictionaryRef)attrs, &out);
	}
	if (out && CVPixelBufferLockBaseAddress(out, 0) == kCVReturnSuccess) {
		uint8_t table[256];
		for (int i = 0; i < 256; i++) {
			table[i] = (uint8_t)fmin(255, i * fmin(gain, LIGHT_MOST) + 0.5);
		}
		const uint8_t *lut = table;     /* (a block cannot capture an array) */
		uint8_t *to = CVPixelBufferGetBaseAddress(out);
		size_t to_stride = CVPixelBufferGetBytesPerRow(out);
		dispatch_apply(4, DISPATCH_APPLY_AUTO, ^(size_t part) {
			for (size_t y = h * part / 4; y < h * (part + 1) / 4; y++) {
				const uint8_t *a = from + y * stride;
				uint8_t *b = to + y * to_stride;
				for (size_t x = 0; x < w; x++, a += 4, b += 4) {
					b[0] = lut[a[0]];
					b[1] = lut[a[1]];
					b[2] = lut[a[2]];
					b[3] = 255;
				}
			}
		});
		CVPixelBufferUnlockBaseAddress(out, 0);
	}
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
	return out ?: CVPixelBufferRetain(pb);
}

/* The least width of a face, as a share of the picture, that a scan compares: 48 points of 480. Measured as above: a face
 * of 0.10 still matches itself at 0.96 on average and nobody else above 0.78, as one of 0.40 does. */
#define SCAN_WIDTH      0.10
#define ENROLL_WIDTH    0.15

static void
do_scan(int s, int ms)
{
	if (!prints.count) {
		reply(s, "NOTENROLLED");
		return;
	}
	if (!faceprint_works()) {
		reply(s, "ERROR no faceprint");
		return;
	}
	if (!prints_usable()) {
		reply(s, "NOTENROLLED");
		return;
	}
	ms = ms < 500 ? 500 : ms > 10000 ? 10000 : ms;
	struct camera c;
	uint64_t asked = mach_absolute_time();
	if (!camera_open(&c)) {
		reply(s, "ERROR camera");
		return;
	}
	uint64_t t0 = mach_absolute_time();
	double best = -1, first_frame = -1, first_face = -1, widest = 0, looking = 0;
	int faces = 0, small = 0, prints_made = 0, lifted = 0, darkest = 255, brightest = 0;
	BOOL matched = NO;
	while (ms_since(t0) < ms && !client_gone(s)) {
		if (!camera_frame(&c)) {
			break;
		}
		if (first_frame < 0) {
			first_frame = ms_since(asked);
		}
		@autoreleasepool {
			uint64_t begun = mach_absolute_time();
			int top;
			CVPixelBufferRef pb = readable_picture(visionFrame, &top);
			lifted += pb != visionFrame;
			darkest = top < darkest ? top : darkest;
			brightest = top > brightest ? top : brightest;
			VNFaceObservation *face = pb ? find_face(pb) : nil;
			looking += ms_since(begun);
			double width = face ? face.boundingBox.size.width : 0;
			widest = width > widest ? width : widest;
			if (face && width < SCAN_WIDTH) {
				small++;
			} else if (face) {
				faces++;
				if (first_face < 0) {
					first_face = ms_since(asked);
				}
				NSError *e = nil;
				NSData *fp = faceprint(pb, face, &e);
				if (fp) {
					prints_made++;
				} else if (faces == 1) {
					char b[240];
					say("scan: no faceprint (%s)", err_text(e, b, sizeof(b)));
				}
				for (NSData *p in fp ? prints : @[]) {
					double sc = cosine(fp, p);
					best = sc > best ? sc : best;
				}
				matched = best >= threshold;
			}
			if (pb) {
				CVPixelBufferRelease(pb);
			}
		}
		if (matched) {
			break;
		}
	}
	/* (the answer first: stopping the camera session takes its time, and the lock screen is waiting) */
	if (matched) {
		reply(s, "MATCH %.3f", best);
	} else if (faces) {
		reply(s, "NOMATCH %.3f", best);
	} else {
		reply(s, "NOFACE");
	}
	say("scan: %s, best %.3f (threshold %.2f), %d frames, %d faces, %d prints, %.0f ms; first frame after %.0f ms, first face "
	    "after %.0f ms; %d faces too small, widest %.2f; light %d..%d, %d frames lifted; %.0f ms a frame to look",
	    matched ? "MATCH" : faces ? "no match" : "no face", best, threshold, c.frames, faces, prints_made, ms_since(asked),
	    first_frame, first_face, small, widest, darkest, brightest, lifted, c.frames ? looking / c.frames : 0);
	camera_close(&c);
}

/*
 * ENROLL: Apple's enrolment asks for two slow circles of the head. The pictures are looked at from the request until the
 * client says FINISH (Apple's screen decides when its ring was full twice, or that a partial capture is enough), so its ring
 * always has a head to follow; until 2027-01 this ended after 8 prints, about six seconds, and the ring froze half full.
 * Every frame is told as FACE. The prints are one of the straight look, one for each of 16 directions, and one more for
 * each of 8 sides turned wide (turn.h): TURN_PRINTS = 25 at most. Nothing is saved before FINISH.
 *
 * The threshold stays 0.90. A scan takes the best of all prints, so more prints may not bring in strangers:
 *  - each is kept only if it is the face of the first one: SAME_MEAN against the average of those kept (the old limit, then
 *    asked at the end) and SAME_CENTRE against the straight one (the old pairwise limit). One that is not is left out and
 *    its direction stays wanted; CHANGED_MOST in a row end the enrolment.
 *  - 25 is the order of what two scans of 8 were to keep (16). Measured on a Mac with this faceprint: 14 different faces of
 *    stock pictures (mostly children, two drawn: a small sample) gave 0.3 to 0.78 against each other, 0.83 at worst in any
 *    size and light tried.
 */
#define ENROLL_TIME     300000  /* ms, for somebody who walks away */
#define SAME_MEAN       0.80
#define SAME_CENTRE     0.55
#define CHANGED_MOST    12

/* the average of some prints, unit length */
static NSData *
average(NSArray *some)
{
	float mean[PRINT_FLOATS] = { 0 };
	double n2 = 0;
	for (NSData *g in some) {
		const float *v = g.bytes;
		for (int i = 0; i < PRINT_FLOATS; i++) {
			mean[i] += v[i];
		}
	}
	for (int i = 0; i < PRINT_FLOATS; i++) {
		n2 += (double)mean[i] * mean[i];
	}
	for (int i = 0; i < PRINT_FLOATS; i++) {
		mean[i] = (float)(mean[i] / sqrt(n2 > 0 ? n2 : 1));
	}
	return [NSData dataWithBytes:mean length:sizeof(mean)];
}

static BOOL
same_person(NSArray *kept, NSData *one)
{
	return kept.count == 0 || (cosine(one, average(kept)) >= SAME_MEAN && cosine(one, kept[0]) >= SAME_CENTRE);
}

/* the prints an enrolment may save: those still like the average of them all */
static NSMutableArray *
consistent(NSArray *got, double *worst)
{
	NSMutableArray *keep = [NSMutableArray array];
	NSData *avg = average(got);
	*worst = 1;
	for (NSData *g in got) {
		double sc = cosine(g, avg);
		if (sc >= SAME_MEAN) {
			[keep addObject:g];
			*worst = sc < *worst ? sc : *worst;
		}
	}
	return keep;
}

static void
do_enroll(int s, BOOL faces, BOOL frames)
{
	say("enroll: request received (pictures from the screen %d)", frames);
	if (!faceprint_works()) {
		reply(s, "ERROR no faceprint");
		return;
	}
	struct camera c = { .client = frames ? s : -1 };
	if (!frames && !camera_open(&c)) {
		say("enroll: front camera could not be opened");
		reply(s, "ERROR camera");
		return;
	}
	NSMutableArray *got = [NSMutableArray array];
	struct turn turn = { 0 };
	double cx0 = -1, cy0 = -1;
	BOOL said_noprint = NO, gone = NO;
	int faces_seen = 0, empty = 0, changed = 0, others = 0;
	uint64_t t0 = mach_absolute_time();
	while (ms_since(t0) < ENROLL_TIME && !c.finish) {
		if (!frames) {
			gone = client_gone(s);
			c.finish = !gone && client_finished(s);
			if (gone || c.finish) {
				break;
			}
		}
		if (!camera_frame(&c)) {
			/* (Apple's screen may hold its camera back between its two scans, until "Continue": each wait is 2 to 6 s) */
			if (c.finish || c.gone || ++empty >= (c.frames ? 20 : 3)) {
				gone = c.gone;
				break;
			}
			continue;
		}
		empty = 0;
		@autoreleasepool {
			int top;
			CVPixelBufferRef pb = readable_picture(visionFrame, &top);
			VNFaceObservation *face = pb ? find_face(pb) : nil;
			double yaw = face.yaw ? face.yaw.doubleValue : 0, pitch = face.pitch ? face.pitch.doubleValue : 0;
			double roll = face.roll ? face.roll.doubleValue : 0, width = face ? face.boundingBox.size.width : 0;
			if (face) {
				faces_seen++;
				/* (27) a detector that gives no head angles (the legacy FaceCore one): guessed from where the face is in the
				 * picture against the first one seen. Vision's y goes up; its pitch is + looking down. */
				double cx = CGRectGetMidX(face.boundingBox), cy = CGRectGetMidY(face.boundingBox);
				if (cx0 < 0) {
					cx0 = cx;
					cy0 = cy;
				}
				yaw = face.yaw ? yaw : (cx - cx0) * 2.0;
				pitch = face.pitch ? pitch : (cy0 - cy) * 2.0;
			}
			int sector = -1;
			enum turn_want want = face && width >= ENROLL_WIDTH ? turn_look(&turn, yaw, pitch, &sector) : TURN_NOTHING;
			if (faces) {
				reply(s, "FACE %d %.3f %.3f %.3f %.3f %d", face != nil, yaw, pitch, roll, width, sector);
			}
			if (want != TURN_NOTHING) {
				NSError *e = nil;
				NSData *fp = faceprint(pb, face, &e);
				if (!fp && !said_noprint) {
					char b[240];
					said_noprint = YES;
					say("enroll: no faceprint (%s)", err_text(e, b, sizeof(b)));
				}
				if (fp && !same_person(got, fp)) {
					others++;
					changed++;
				} else if (fp) {
					changed = 0;
					[got addObject:fp];
					turn_keep(&turn, want, sector);
					/* + the most and the least there can be, and the head angle of this print (radians) */
					reply(s, "PROGRESS %lu %d %d %.3f %.3f", (unsigned long)got.count, TURN_PRINTS, TURN_ENOUGH, yaw, pitch);
				}
			}
			if (pb) {
				CVPixelBufferRelease(pb);
			}
		}
		if (changed >= CHANGED_MOST) {
			break;
		}
	}
	say("enroll: %s after %.0f s: %lu prints, %d of %d directions, %d wide, %d not like the first, %d frames, %d faces",
	    c.finish ? "finish" : gone ? "cancelled" : changed >= CHANGED_MOST ? "another face" : empty ? "no pictures" : "time is up",
	    ms_since(t0) / 1000, (unsigned long)got.count, turn_bits(turn.near), TURN_SECTORS, turn_bits(turn.wide), others, c.frames,
	    faces_seen);
	double worst = 1;
	NSMutableArray *keep = consistent(got, &worst);
	if (!c.finish || keep.count < TURN_ENOUGH) {
		reply(s, "ERROR %s", gone ? "cancelled" : changed >= CHANGED_MOST ? "the face changed" : c.finish ?
		    "not enough head angles" : "the scan stopped");
		camera_close(&c);
		return;
	}
	NSMutableArray *before = prints;
	prints = keep;
	BOOL ok = save_store();
	if (!ok) {
		prints = before;
	}
	say("enroll: %lu prints kept of %lu (worst to the average %.3f), saved %d", (unsigned long)keep.count,
	    (unsigned long)got.count, worst, ok);
	reply(s, ok ? "ENROLLED %lu" : "ERROR saving", (unsigned long)prints.count);
	camera_close(&c);
}

/* ---- who may ask ------------------------------------------------------------------------------------------------------- */

static BOOL
allowed_peer(int s)
{
	pid_t pid = 0;
	socklen_t len = sizeof(pid);
	if (getsockopt(s, SOL_LOCAL, LOCAL_PEERPID, &pid, &len) != 0 || pid <= 0) {
		return NO;
	}
	char path[1024] = { 0 };
	if (proc_pidpath(pid, path, sizeof(path)) <= 0) {
		return NO;
	}
	/* (both read in 24A437's root file system, 2026-11-26) */
	static const char *const ok[] = {
		"/System/Library/CoreServices/SpringBoard.app/SpringBoard",
		"/Applications/Preferences.app/Preferences",
	};
	for (size_t i = 0; i < sizeof(ok) / sizeof(ok[0]); i++) {
		if (strcmp(path, ok[i]) == 0) {
			return YES;
		}
	}
	say("refused a request from %s (pid %d)", path, pid);
	return NO;
}

static void
serve(int s)
{
	char line[64];
	size_t n = 0;
	while (n < sizeof(line) - 1) {
		ssize_t r = recv(s, line + n, 1, 0);
		if (r <= 0) {
			return;
		}
		if (line[n] == '\n') {
			break;
		}
		n++;
	}
	line[n] = 0;
	int ms = 0;
	if (sscanf(line, "SCAN %d", &ms) == 1) {
		do_scan(s, ms);
	} else if (strncmp(line, "ENROLL", 6) == 0 && (line[6] == 0 || line[6] == ' ')) {
		/* ENROLL [FACES] [FRAMES]: FACES = every frame told */
		do_enroll(s, strstr(line, " FACES") != NULL, strstr(line, " FRAMES") != NULL);
	} else if (strcmp(line, "RESET") == 0) {
		[prints removeAllObjects];
		save_store();
		say("reset: no face enrolled");
		reply(s, "OK");
	} else if (strcmp(line, "STATUS") == 0) {
		/* (no faceprint revision known yet: the prints count as they are) */
		reply(s, "STATUS %lu %.2f", (unsigned long)(fp_revision && !prints_usable() ? 0 : prints.count), threshold);
	} else {
		reply(s, "ERROR unknown request");
	}
}

/* ---- the self-test, once per boot, in a child of its own --------------------------------------------------------------- */

static int
selftest(void)
{
	@autoreleasepool {
		CVPixelBufferRef pb = grey_picture();
		if (!pb) {
			say("selftest: FAIL no picture buffer");
			return 1;
		}
		char b[240];
		int ok = 0;
		NSError *e = nil;
		NSArray *f = detect(pb, 0, &e);
		say("selftest: face detector (default): %s", f ? "ok" : err_text(e, b, sizeof(b)));
		ok |= f ? 1 : 0;
		NSUInteger legacy = legacy_detector();
		if (legacy) {
			e = nil;
			f = detect(pb, legacy, &e);
			say("selftest: face detector (legacy FaceCore %lu): %s", (unsigned long)legacy, f ? "ok" : err_text(e, b, sizeof(b)));
			ok |= f ? 2 : 0;
		}
		VNFaceObservation *fake = [VNFaceObservation observationWithBoundingBox:CGRectMake(0.25, 0.3, 0.5, 0.4)];
		e = nil;
		NSData *fp = fake ? faceprint(pb, fake, &e) : nil;
		say("selftest: faceprint (revision %lu): %s", (unsigned long)fp_revision,
		    fp ? "ok, 128 values" : e ? err_text(e, b, sizeof(b)) : "no print (no error: a blank picture may give none)");
		ok |= fp ? 4 : 0;
		CVPixelBufferRelease(pb);
		BOOL pass = (ok & 3) && fp_revision && (fp || !e);      /* (an error: no model, no print of any face) */
		say("selftest: %s (detector %s, faceprint %s)", pass ? "PASS" : "FAIL",
		    ok & 1 ? "default" : ok & 2 ? "legacy" : "NONE", fp ? "ok" : fp_revision && !e ? "revision set" : "NONE");
		return pass ? 0 : 1;
	}
}

/* MobileGestalt reads its CacheExtra before Settings chooses the passcode pane.
 * MobileGestaltHelper creates or replaces the cache well after launchd starts the "gestalt" job (a minute later on
 * 24C69), and iKernel has no vnode events for launchd's WatchPaths, so the daemon keeps the answer there itself. */
enum { GESTALT_SET, GESTALT_FAILED, GESTALT_ABSENT };

static int
configure_gestalt(void)
{
    struct stat before, current;
    if (lstat(GESTALT_CACHE, &before) != 0) return errno == ENOENT ? GESTALT_ABSENT : GESTALT_FAILED;
    if (!S_ISREG(before.st_mode)) return 1;
    NSData *data = [NSData dataWithContentsOfFile:@GESTALT_CACHE];
    if (!data) return 1;
    NSPropertyListFormat format;
    id plist = [NSPropertyListSerialization propertyListWithData:data
        options:NSPropertyListMutableContainersAndLeaves format:&format error:NULL];
    if (![plist isKindOfClass:NSMutableDictionary.class]) return 1;
    id extra = plist[@"CacheExtra"];
    if (extra && ![extra isKindOfClass:NSMutableDictionary.class]) return 1;
    if (!extra) plist[@"CacheExtra"] = extra = [NSMutableDictionary dictionary];
    if (CFGetTypeID((__bridge CFTypeRef)(extra[@PEARL_CACHE_KEY] ?: NSNull.null)) == CFBooleanGetTypeID()
        && [extra[@PEARL_CACHE_KEY] boolValue]) return 0;
    extra[@PEARL_CACHE_KEY] = @YES;
    NSData *out = [NSPropertyListSerialization dataWithPropertyList:plist format:NSPropertyListBinaryFormat_v1_0
                                                           options:0 error:NULL];
    if (!out) return 1;
    char tmp[] = GESTALT_CACHE ".oneios.XXXXXX";
    int fd = mkstemp(tmp);
    if (fd < 0) return 1;
    BOOL ok = fchown(fd, before.st_uid, before.st_gid) == 0 && fchmod(fd, before.st_mode & 0777) == 0;
    const uint8_t *bytes = out.bytes;
    size_t left = out.length;
    while (ok && left) {
        ssize_t n = write(fd, bytes, left);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { ok = NO; break; }
        bytes += n; left -= (size_t)n;
    }
    if (ok) ok = fsync(fd) == 0;
    if (close(fd) != 0) ok = NO;
    if (ok) ok = lstat(GESTALT_CACHE, &current) == 0 && current.st_dev == before.st_dev
        && current.st_ino == before.st_ino && current.st_size == before.st_size
        && current.st_mtime == before.st_mtime;
    if (ok) ok = rename(tmp, GESTALT_CACHE) == 0;
    if (!ok) { unlink(tmp); return 1; }
    say("MobileGestalt: PearlIDCapability set in CacheExtra");
    return GESTALT_SET;
}

/* One lstat while the cache is the one already seen to have the answer. */
static int
keep_gestalt(void)
{
    static struct stat seen;
    static int last = -1;
    struct stat now;
    if (last == GESTALT_SET && lstat(GESTALT_CACHE, &now) == 0 && now.st_ino == seen.st_ino && now.st_dev == seen.st_dev
        && now.st_size == seen.st_size && now.st_mtime == seen.st_mtime) return GESTALT_SET;
    int state = configure_gestalt();
    if (state == GESTALT_SET && lstat(GESTALT_CACHE, &seen) != 0) state = GESTALT_ABSENT;
    if (state == GESTALT_FAILED && last != state) say("MobileGestalt: PearlIDCapability could not be set: %s", strerror(errno));
    last = state;
    return state;
}

int
main(int argc, char **argv)
{
	@autoreleasepool {
		signal(SIGPIPE, SIG_IGN);
        if (argc > 1 && strcmp(argv[1], "gestalt") == 0) return configure_gestalt() == GESTALT_FAILED;
		if (argc > 1 && strcmp(argv[1], "selftest") == 0) {
			return selftest();
		}
		load_store();
		unlink(SOCKET_PATH);
		int ls = socket(AF_UNIX, SOCK_STREAM, 0);
		struct sockaddr_un a = { .sun_family = AF_UNIX };
		strlcpy(a.sun_path, SOCKET_PATH, sizeof(a.sun_path));
		if (ls < 0 || bind(ls, (struct sockaddr *)&a, sizeof(a)) != 0 || listen(ls, 4) != 0) {
			say("socket %s: %s", SOCKET_PATH, strerror(errno));
			return 1;
		}
		chmod(SOCKET_PATH, 0666);       /* SpringBoard and Settings run as mobile; who may ask is checked per request */
		say("ready: %lu prints enrolled (revision %lu), threshold %.2f", (unsigned long)prints.count,
		    (unsigned long)store_revision, threshold);
		/* Vision initializes its models only for an actual scan. Running the
		 * diagnostic at launch competes with SpringBoard during boot. */
		/* The cache is looked for every 10 s until it is there, for 10 minutes at most; after that only a request
		 * (Settings opening, a scan) looks again, so an idle daemon never wakes. */
		int looks = 60;
		for (;;) {
			BOOL waiting = keep_gestalt() != GESTALT_SET && looks > 0;
			struct pollfd p = { .fd = ls, .events = POLLIN };
			if (poll(&p, 1, waiting ? 10000 : -1) == 0) {
				looks--;
				continue;
			}
			int s = accept(ls, NULL, NULL);
			if (s < 0) {
				if (errno != EINTR) {
					sleep(1);
				}
				continue;
			}
			struct timeval tv = { .tv_sec = 40 };
			setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
			int on = 1;
			setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof(on));
			if (allowed_peer(s)) {
				@autoreleasepool {
					(void)keep_gestalt();   /* before the answer: Settings asks STATUS before it picks its pane */
					serve(s);
				}
			}
			close(s);
		}
	}
}

