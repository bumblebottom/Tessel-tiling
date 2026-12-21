//! Raw bindings: CoreFoundation, CoreGraphics, Accessibility (HIServices) and the
//! read-only parts of SkyLight that work with SIP enabled (no scripting addition).
#![allow(
    non_upper_case_globals,
    non_snake_case,
    dead_code,
    clippy::missing_safety_doc
)]

use std::ffi::c_void;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = CFTypeRef;
pub type CFArrayRef = CFTypeRef;
pub type CFDictionaryRef = CFTypeRef;
pub type CFNumberRef = CFTypeRef;
pub type CFDataRef = CFTypeRef;
pub type CFRunLoopRef = CFTypeRef;
pub type CFRunLoopSourceRef = CFTypeRef;
pub type CFRunLoopTimerRef = CFTypeRef;
pub type CFAllocatorRef = CFTypeRef;
pub type CFIndex = isize;
pub type CFTypeID = usize;
pub type AXUIElementRef = CFTypeRef;
pub type AXObserverRef = CFTypeRef;
pub type AXValueRef = CFTypeRef;
pub type AXError = i32;
pub type CGWindowID = u32;
pub type CGDirectDisplayID = u32;
pub type Cid = i32;

pub const kAXErrorSuccess: AXError = 0;
pub const kAXErrorCannotComplete: AXError = -25204;
pub const kAXErrorInvalidUIElement: AXError = -25202;
pub const kAXErrorNotificationAlreadyRegistered: AXError = -25209;
pub const kAXValueCGPointType: u32 = 1;
pub const kAXValueCGSizeType: u32 = 2;
pub const kCFStringEncodingUTF8: u32 = 0x0800_0100;
// CFNumberType is CF_ENUM(CFIndex, ...): 64-bit
pub const kCFNumberSInt32Type: CFIndex = 3;
pub const kCFNumberSInt64Type: CFIndex = 4;
pub const kCFNumberDoubleType: CFIndex = 13;

pub const kCGWindowListOptionAll: u32 = 0;
pub const kCGWindowListOptionOnScreenOnly: u32 = 1;
pub const kCGWindowListExcludeDesktopElements: u32 = 1 << 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

#[repr(C)]
pub struct CFArrayCallBacks {
    _p: [u8; 0],
}

#[repr(C)]
pub struct CFRunLoopSourceContext {
    pub version: CFIndex,
    pub info: *mut c_void,
    pub retain: *const c_void,
    pub release: *const c_void,
    pub copy_description: *const c_void,
    pub equal: *const c_void,
    pub hash: *const c_void,
    pub schedule: *const c_void,
    pub cancel: *const c_void,
    pub perform: extern "C" fn(*mut c_void),
}

#[repr(C)]
pub struct CFRunLoopTimerContext {
    pub version: CFIndex,
    pub info: *mut c_void,
    pub retain: *const c_void,
    pub release: *const c_void,
    pub copy_description: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ProcessSerialNumber {
    pub high: u32,
    pub low: u32,
}

pub type AXObserverCallback = extern "C" fn(
    observer: AXObserverRef,
    element: AXUIElementRef,
    notification: CFStringRef,
    refcon: *mut c_void,
);
pub type CFRunLoopTimerCallBack = extern "C" fn(timer: CFRunLoopTimerRef, info: *mut c_void);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub static kCFTypeArrayCallBacks: CFArrayCallBacks;
    pub static kCFRunLoopDefaultMode: CFStringRef;
    pub static kCFRunLoopCommonModes: CFStringRef;
    pub static kCFBooleanTrue: CFTypeRef;
    pub static kCFBooleanFalse: CFTypeRef;

    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    pub fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    pub fn CFStringGetTypeID() -> CFTypeID;
    pub fn CFNumberGetTypeID() -> CFTypeID;
    pub fn CFArrayGetTypeID() -> CFTypeID;
    pub fn CFBooleanGetTypeID() -> CFTypeID;
    pub fn CFDictionaryGetTypeID() -> CFTypeID;
    pub fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    pub fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        len: CFIndex,
        enc: u32,
        external: u8,
    ) -> CFStringRef;
    pub fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    pub fn CFStringGetMaximumSizeForEncoding(len: CFIndex, enc: u32) -> CFIndex;
    pub fn CFStringGetCString(s: CFStringRef, buf: *mut u8, size: CFIndex, enc: u32) -> u8;
    pub fn CFNumberCreate(alloc: CFAllocatorRef, ty: CFIndex, ptr: *const c_void) -> CFNumberRef;
    pub fn CFNumberGetValue(n: CFNumberRef, ty: CFIndex, ptr: *mut c_void) -> u8;
    pub fn CFArrayCreate(
        alloc: CFAllocatorRef,
        values: *const CFTypeRef,
        n: CFIndex,
        cb: *const CFArrayCallBacks,
    ) -> CFArrayRef;
    pub fn CFArrayGetCount(a: CFArrayRef) -> CFIndex;
    pub fn CFArrayGetValueAtIndex(a: CFArrayRef, i: CFIndex) -> CFTypeRef;
    pub fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    pub fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, len: CFIndex) -> CFDataRef;

    pub fn CFRunLoopGetMain() -> CFRunLoopRef;
    pub fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    pub fn CFRunLoopRun();
    pub fn CFRunLoopWakeUp(rl: CFRunLoopRef);
    pub fn CFRunLoopAddSource(rl: CFRunLoopRef, src: CFRunLoopSourceRef, mode: CFStringRef);
    pub fn CFRunLoopRemoveSource(rl: CFRunLoopRef, src: CFRunLoopSourceRef, mode: CFStringRef);
    pub fn CFRunLoopSourceCreate(
        alloc: CFAllocatorRef,
        order: CFIndex,
        ctx: *mut CFRunLoopSourceContext,
    ) -> CFRunLoopSourceRef;
    pub fn CFRunLoopSourceSignal(src: CFRunLoopSourceRef);
    pub fn CFRunLoopTimerCreate(
        alloc: CFAllocatorRef,
        fire: f64,
        interval: f64,
        flags: u64,
        order: CFIndex,
        cb: CFRunLoopTimerCallBack,
        ctx: *mut CFRunLoopTimerContext,
    ) -> CFRunLoopTimerRef;
    pub fn CFRunLoopAddTimer(rl: CFRunLoopRef, t: CFRunLoopTimerRef, mode: CFStringRef);
    pub fn CFRunLoopTimerSetNextFireDate(t: CFRunLoopTimerRef, date: f64);
    pub fn CFRunLoopTimerGetNextFireDate(t: CFRunLoopTimerRef) -> f64;
    pub fn CFAbsoluteTimeGetCurrent() -> f64;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub fn AXIsProcessTrusted() -> u8;
    pub fn AXIsProcessTrustedWithOptions(opts: CFDictionaryRef) -> u8;
    pub fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    pub fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    pub fn AXUIElementCopyAttributeValue(
        el: AXUIElementRef,
        attr: CFStringRef,
        out: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementSetAttributeValue(
        el: AXUIElementRef,
        attr: CFStringRef,
        v: CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementIsAttributeSettable(
        el: AXUIElementRef,
        attr: CFStringRef,
        out: *mut u8,
    ) -> AXError;
    pub fn AXUIElementPerformAction(el: AXUIElementRef, action: CFStringRef) -> AXError;
    pub fn AXUIElementGetPid(el: AXUIElementRef, pid: *mut i32) -> AXError;
    pub fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, secs: f32) -> AXError;
    pub fn AXUIElementCopyElementAtPosition(
        app: AXUIElementRef,
        x: f32,
        y: f32,
        out: *mut AXUIElementRef,
    ) -> AXError;
    pub fn AXObserverCreate(pid: i32, cb: AXObserverCallback, out: *mut AXObserverRef) -> AXError;
    pub fn AXObserverAddNotification(
        o: AXObserverRef,
        el: AXUIElementRef,
        n: CFStringRef,
        refcon: *mut c_void,
    ) -> AXError;
    pub fn AXObserverRemoveNotification(
        o: AXObserverRef,
        el: AXUIElementRef,
        n: CFStringRef,
    ) -> AXError;
    pub fn AXObserverGetRunLoopSource(o: AXObserverRef) -> CFRunLoopSourceRef;
    pub fn AXValueCreate(ty: u32, ptr: *const c_void) -> AXValueRef;
    pub fn AXValueGetValue(v: AXValueRef, ty: u32, ptr: *mut c_void) -> u8;
    pub fn AXValueGetTypeID() -> CFTypeID;

    // private but long-stable; used by every macOS tiler
    pub fn _AXUIElementGetWindow(el: AXUIElementRef, wid: *mut CGWindowID) -> AXError;
    pub fn _AXUIElementCreateWithRemoteToken(data: CFDataRef) -> AXUIElementRef;

    // Carbon process manager (deprecated, still present)
    pub fn GetProcessForPID(pid: i32, psn: *mut ProcessSerialNumber) -> i32;
    pub fn GetProcessPID(psn: *const ProcessSerialNumber, pid: *mut i32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub static kCGWindowNumber: CFStringRef;
    pub static kCGWindowOwnerPID: CFStringRef;
    pub static kCGWindowOwnerName: CFStringRef;
    pub static kCGWindowLayer: CFStringRef;
    pub static kCGWindowBounds: CFStringRef;
    pub static kCGWindowAlpha: CFStringRef;
    pub static kCGWindowIsOnscreen: CFStringRef;

    pub fn CGWindowListCopyWindowInfo(option: u32, rel: CGWindowID) -> CFArrayRef;
    pub fn CGRectMakeWithDictionaryRepresentation(d: CFDictionaryRef, r: *mut CGRect) -> u8;
    pub fn CGMainDisplayID() -> CGDirectDisplayID;
    pub fn CGDisplayBounds(d: CGDirectDisplayID) -> CGRect;
    pub fn CGGetActiveDisplayList(max: u32, out: *mut CGDirectDisplayID, count: *mut u32) -> i32;
    pub fn CGDisplayCreateUUIDFromDisplayID(d: CGDirectDisplayID) -> CFTypeRef;
    pub fn CGEventCreate(src: CFTypeRef) -> CFTypeRef;
    pub fn CGEventGetLocation(e: CFTypeRef) -> CGPoint;
    pub fn CGWarpMouseCursorPosition(p: CGPoint) -> i32;
    pub fn CGEventSourceButtonState(state: i32, button: u32) -> u8;
    pub fn CGEventSourceFlagsState(state: i32) -> u64;
}

pub type CGEventTapCallBack = extern "C" fn(
    proxy: *const c_void,
    ty: u32,
    event: CFTypeRef,
    refcon: *mut c_void,
) -> CFTypeRef;
pub const kCGEventLeftMouseDown: u32 = 1;
pub const kCGEventLeftMouseUp: u32 = 2;
pub const kCGEventRightMouseDown: u32 = 3;
pub const kCGEventRightMouseUp: u32 = 4;
pub const kCGEventMouseMoved: u32 = 5;
pub const kCGEventLeftMouseDragged: u32 = 6;
pub const kCGEventRightMouseDragged: u32 = 7;
pub const kCGEventKeyDown: u32 = 10;
pub const kCGKeyboardEventAutorepeat: u32 = 8;
pub const kCGKeyboardEventKeycode: u32 = 9;
pub const kCGEventSourceUserData: u32 = 42;
pub const kCGEventTapDisabledByTimeout: u32 = 0xFFFF_FFFE;
pub const kCGEventTapDisabledByUserInput: u32 = 0xFFFF_FFFF;
pub const kCGEventFlagMaskShift: u64 = 0x0002_0000;
pub const kCGEventFlagMaskControl: u64 = 0x0004_0000;
pub const kCGEventFlagMaskAlternate: u64 = 0x0008_0000;
pub const kCGEventFlagMaskCommand: u64 = 0x0010_0000;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        mask: u64,
        cb: CGEventTapCallBack,
        refcon: *mut c_void,
    ) -> CFTypeRef;
    pub fn CGEventTapEnable(tap: CFTypeRef, enable: bool);
    pub fn CGEventCreateKeyboardEvent(src: CFTypeRef, key: u16, down: bool) -> CFTypeRef;
    pub fn CGEventCreateMouseEvent(src: CFTypeRef, ty: u32, p: CGPoint, button: u32) -> CFTypeRef;
    pub fn CGEventSetFlags(e: CFTypeRef, flags: u64);
    pub fn CGEventSourceCreate(state: i32) -> CFTypeRef;
    pub fn CGEventPost(tap: u32, e: CFTypeRef);
    pub fn CGEventGetFlags(e: CFTypeRef) -> u64;
    pub fn CGEventGetIntegerValueField(e: CFTypeRef, field: u32) -> i64;
    pub fn CGEventSetIntegerValueField(e: CFTypeRef, field: u32, value: i64);
    pub fn CFMachPortCreateRunLoopSource(
        a: CFAllocatorRef,
        port: CFTypeRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
}

#[link(name = "SkyLight", kind = "framework")]
extern "C" {
    pub fn SLSFindWindowAndOwner(
        cid: Cid,
        zero: i32,
        one: i32,
        zero_again: i32,
        screen_point: *const CGPoint,
        window_point: *mut CGPoint,
        wid: *mut u32,
        wcid: *mut Cid,
    ) -> i32;
    pub fn SLSMainConnectionID() -> Cid;
    pub fn SLSGetActiveSpace(cid: Cid) -> u64;
    pub fn SLSCopyManagedDisplaySpaces(cid: Cid) -> CFArrayRef;
    pub fn SLSCopyManagedDisplayForSpace(cid: Cid, sid: u64) -> CFStringRef;
    pub fn SLSSpaceGetType(cid: Cid, sid: u64) -> i32;
    pub fn SLSCopySpacesForWindows(cid: Cid, mask: i32, wids: CFArrayRef) -> CFArrayRef;
    pub fn SLSCopyWindowsWithOptionsAndTags(
        cid: Cid,
        owner: u32,
        spaces: CFArrayRef,
        options: u32,
        set_tags: *mut u64,
        clear_tags: *mut u64,
    ) -> CFArrayRef;
    pub fn SLSWindowQueryWindows(cid: Cid, wids: CFArrayRef, count: i32) -> CFTypeRef;
    pub fn SLSWindowQueryResultCopyWindows(q: CFTypeRef) -> CFTypeRef;
    pub fn SLSWindowIteratorAdvance(it: CFTypeRef) -> u8;
    pub fn SLSWindowIteratorGetParentID(it: CFTypeRef) -> u32;
    pub fn SLSWindowIteratorGetWindowID(it: CFTypeRef) -> u32;
    pub fn SLSWindowIteratorGetTags(it: CFTypeRef) -> u64;
    pub fn SLSWindowIteratorGetAttributes(it: CFTypeRef) -> u64;
    pub fn SLSWindowIteratorGetLevel(it: CFTypeRef) -> i32;
    pub fn SLSGetWindowBounds(cid: Cid, wid: u32, frame: *mut CGRect) -> i32;
    pub fn SLSGetWindowOwner(cid: Cid, wid: u32, owner_cid: *mut Cid) -> i32;
    pub fn SLSConnectionGetPID(cid: Cid, pid: *mut i32) -> i32;
    pub fn SLSGetDisplayMenubarHeight(did: CGDirectDisplayID, height: *mut u32) -> i32;
    pub fn _SLPSSetFrontProcessWithOptions(
        psn: *const ProcessSerialNumber,
        wid: u32,
        mode: u32,
    ) -> i32;
    pub fn _SLPSGetFrontProcess(psn: *mut ProcessSerialNumber) -> i32;
    pub fn SLPSPostEventRecordTo(psn: *const ProcessSerialNumber, bytes: *const u8) -> i32;
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    pub fn objc_getClass(name: *const u8) -> *mut c_void;
    pub fn sel_registerName(name: *const u8) -> *mut c_void;
    pub fn objc_msgSend();
}

// CFPreferences, CFUUID and libc bits used in a few places
extern "C" {
    pub fn CFPreferencesAppSynchronize(app: CFStringRef) -> u8;
    pub fn CFPreferencesCopyAppValue(key: CFStringRef, app: CFStringRef) -> CFTypeRef;
    pub fn CFUUIDCreateString(alloc: CFAllocatorRef, uuid: CFTypeRef) -> CFStringRef;
    pub fn kill(pid: i32, sig: i32) -> i32;
    pub fn getuid() -> u32;
}
