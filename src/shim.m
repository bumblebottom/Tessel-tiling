// AppKit side of tessel: runs the NSApplication event loop (so NSScreen stays current),
// forwards NSWorkspace / screen notifications to Rust, and answers screen geometry.
#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <Security/AuthSession.h>
#include <os/lock.h>
#include <stdint.h>
#include <string.h>
#include <sys/sysctl.h>

// Frontmost app's name, kept here so the keyboard tap thread can read it without
// touching AppKit (app-specific key bindings).
static os_unfair_lock g_front_lock = OS_UNFAIR_LOCK_INIT;
static char g_front[256];

static void set_front(NSRunningApplication *app) {
    const char *s = app.localizedName.UTF8String;
    os_unfair_lock_lock(&g_front_lock);
    strlcpy(g_front, s ? s : "", sizeof g_front);
    os_unfair_lock_unlock(&g_front_lock);
}

int tessel_frontmost(char *buf, int len) {
    if (len <= 0) return 0;
    os_unfair_lock_lock(&g_front_lock);
    strlcpy(buf, g_front, (size_t)len);
    os_unfair_lock_unlock(&g_front_lock);
    return (int)strlen(buf);
}

// Key code that types `ch` (no modifiers) on the current keyboard layout, or -1.
// Main thread (Text Input Sources).
int tessel_keycode_for_char(uint32_t ch) {
    @autoreleasepool {
        TISInputSourceRef src = TISCopyCurrentKeyboardLayoutInputSource();
        CFDataRef data = src ? TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData) : NULL;
        // Non-ASCII input methods (e.g. CJK IMEs) have no uchr table; fall back to the
        // current ASCII-capable keyboard layout before giving up.
        if (!data) {
            if (src) CFRelease(src);
            src = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
            data = src ? TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData) : NULL;
        }
        if (!src) return -1;
        int found = -1;
        if (data && CFDataGetLength(data) > 0) {
            const UCKeyboardLayout *layout = (const UCKeyboardLayout *)CFDataGetBytePtr(data);
            for (UInt16 code = 0; layout && code < 128 && found < 0; code++) {
                UInt32 dead = 0;
                UniChar out[4];
                UniCharCount n = 0;
                if (UCKeyTranslate(layout, code, kUCKeyActionDown, 0, LMGetKbdType(),
                                   kUCKeyTranslateNoDeadKeysBit, &dead, 4, &n, out) == noErr
                    && n == 1 && out[0] == ch)
                    found = code;
            }
        }
        CFRelease(src);
        return found;
    }
}

typedef void (*tessel_event_cb)(int kind, int pid);
static tessel_event_cb g_cb;

enum {
    EV_LAUNCHED = 1,
    EV_TERMINATED = 2,
    EV_ACTIVATED = 3,
    EV_SPACE = 4,
    EV_SCREENS = 5,
    EV_WOKE = 6,
    EV_HIDDEN = 7,
    EV_UNHIDDEN = 8,
    EV_KEYBOARD = 9,
};

static int pid_of(NSNotification *n) {
    NSRunningApplication *app = n.userInfo[NSWorkspaceApplicationKey];
    return app ? (int)app.processIdentifier : 0;
}

void tessel_app_init(tessel_event_cb cb) {
    g_cb = cb;
    [NSApplication sharedApplication];
    // no Dock icon, never takes focus
    [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
    set_front([[NSWorkspace sharedWorkspace] frontmostApplication]);
    NSNotificationCenter *wc = [[NSWorkspace sharedWorkspace] notificationCenter];
    NSOperationQueue *main = [NSOperationQueue mainQueue];
    struct { NSNotificationName name; int kind; } ws[] = {
        { NSWorkspaceDidLaunchApplicationNotification, EV_LAUNCHED },
        { NSWorkspaceDidTerminateApplicationNotification, EV_TERMINATED },
        { NSWorkspaceDidActivateApplicationNotification, EV_ACTIVATED },
        { NSWorkspaceActiveSpaceDidChangeNotification, EV_SPACE },
        { NSWorkspaceDidWakeNotification, EV_WOKE },
        { NSWorkspaceDidHideApplicationNotification, EV_HIDDEN },
        { NSWorkspaceDidUnhideApplicationNotification, EV_UNHIDDEN },
    };
    for (size_t i = 0; i < sizeof ws / sizeof ws[0]; i++) {
        int kind = ws[i].kind;
        [wc addObserverForName:ws[i].name object:nil queue:main usingBlock:^(NSNotification *n) {
            if (kind == EV_ACTIVATED) set_front(n.userInfo[NSWorkspaceApplicationKey]);
            if (g_cb) g_cb(kind, pid_of(n));
        }];
    }
    [[NSDistributedNotificationCenter defaultCenter]
        addObserverForName:(__bridge NSString *)kTISNotifySelectedKeyboardInputSourceChanged
                    object:nil queue:main usingBlock:^(NSNotification *n) {
        (void)n;
        if (g_cb) g_cb(EV_KEYBOARD, 0);
    }];
    [[NSNotificationCenter defaultCenter] addObserverForName:NSApplicationDidChangeScreenParametersNotification
                                                      object:nil queue:main usingBlock:^(NSNotification *n) {
        (void)n;
        if (g_cb) g_cb(EV_SCREENS, 0);
    }];
}

void tessel_app_run(void) {
    [NSApp run];
}

// Tell menu bar indicators that the workspaces changed (they listen for this name).
void tessel_notify_changed(void) {
    @autoreleasepool {
        [[NSDistributedNotificationCenter defaultCenter]
            postNotificationName:@"io.github.bumblebottom.tessel.changed" object:nil userInfo:nil deliverImmediately:YES];
    }
}

// Displays in window-server coordinates (top-left origin of the primary display).
// frames/visible get 4 doubles per display (x, y, w, h). Returns the count.
int tessel_screens(uint32_t *ids, double *frames, double *visible, int max) {
    @autoreleasepool {
        NSArray<NSScreen *> *screens = [NSScreen screens];
        if (screens.count == 0) return 0;
        double primary_h = screens[0].frame.size.height;
        int n = 0;
        for (NSScreen *s in screens) {
            if (n >= max) break;
            NSNumber *num = s.deviceDescription[@"NSScreenNumber"];
            ids[n] = num ? num.unsignedIntValue : 0;
            NSRect f = s.frame, v = s.visibleFrame;
            frames[4 * n + 0] = f.origin.x;
            frames[4 * n + 1] = primary_h - (f.origin.y + f.size.height);
            frames[4 * n + 2] = f.size.width;
            frames[4 * n + 3] = f.size.height;
            visible[4 * n + 0] = v.origin.x;
            visible[4 * n + 1] = primary_h - (v.origin.y + v.size.height);
            visible[4 * n + 2] = v.size.width;
            visible[4 * n + 3] = v.size.height;
            n++;
        }
        return n;
    }
}

// Display name of a running app (bundle name), into buf. Returns 1 on success.
int tessel_app_name(int pid, char *buf, int len) {
    @autoreleasepool {
        NSRunningApplication *a = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        NSString *name = a.localizedName;
        if (!name || len <= 0) return 0;
        return [name getCString:buf maxLength:(NSUInteger)len encoding:NSUTF8StringEncoding] ? 1 : 0;
    }
}

// Regular (Dock) apps' pids, for observing at startup. Returns the count.
int tessel_regular_apps(int *pids, int max) {
    @autoreleasepool {
        int n = 0;
        for (NSRunningApplication *a in [[NSWorkspace sharedWorkspace] runningApplications]) {
            if (n >= max) break;
            if (a.activationPolicy != NSApplicationActivationPolicyRegular) continue;
            pids[n++] = a.processIdentifier;
        }
        return n;
    }
}

// Names this login: the boot and its security session. Window ids are only valid within
// one. Returns 1 on success.
int tessel_login_session(char *buf, int len) {
    char boot[64];
    size_t n = sizeof boot;
    SecuritySessionId id = 0;
    SessionAttributeBits attrs = 0;
    if (len <= 0 || sysctlbyname("kern.bootsessionuuid", boot, &n, NULL, 0) != 0
        || SessionGetInfo(callerSecuritySession, &id, &attrs) != errSessionSuccess)
        return 0;
    snprintf(buf, (size_t)len, "%s/%u", boot, (unsigned)id);
    return 1;
}

int tessel_pid_for_bundle(const char *bundle) {
    @autoreleasepool {
        NSString *b = [NSString stringWithUTF8String:bundle];
        NSArray *apps = [NSRunningApplication runningApplicationsWithBundleIdentifier:b];
        return apps.count ? ((NSRunningApplication *)apps[0]).processIdentifier : 0;
    }
}
