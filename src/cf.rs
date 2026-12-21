//! Small safe-ish wrappers around CoreFoundation values.
use crate::ffi::*;
use std::ffi::c_void;
use std::ptr;

/// Owned CF reference, released on drop.
pub struct Cf(pub CFTypeRef);

impl Cf {
    /// Take ownership of a +1 reference (Create/Copy rule). Returns None for NULL.
    pub fn own(p: CFTypeRef) -> Option<Cf> {
        if p.is_null() {
            None
        } else {
            Some(Cf(p))
        }
    }
    /// Retain a +0 reference (Get rule).
    pub fn retain(p: CFTypeRef) -> Option<Cf> {
        if p.is_null() {
            None
        } else {
            unsafe { CFRetain(p) };
            Some(Cf(p))
        }
    }
}

impl Clone for Cf {
    fn clone(&self) -> Self {
        if !self.0.is_null() {
            unsafe { CFRetain(self.0) };
        }
        Cf(self.0)
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // Cf(ptr) can be built directly from a Create call that returned NULL
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

// CF objects are thread-safe for retain/release; AX elements may be messaged from any thread.
unsafe impl Send for Cf {}
unsafe impl Sync for Cf {}

pub fn string(s: &str) -> Cf {
    unsafe {
        Cf(CFStringCreateWithBytes(
            ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            kCFStringEncodingUTF8,
            0,
        ))
    }
}

pub fn to_string(s: CFTypeRef) -> Option<String> {
    unsafe {
        if s.is_null() || CFGetTypeID(s) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(s);
        if len < 0 {
            return None;
        }
        let max = CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8);
        if max < 0 {
            return None;
        }
        let max = max + 1;
        let mut buf = vec![0u8; max as usize];
        if CFStringGetCString(s, buf.as_mut_ptr(), max, kCFStringEncodingUTF8) == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        buf.truncate(end);
        String::from_utf8(buf).ok()
    }
}

pub fn number_i64(n: CFTypeRef) -> Option<i64> {
    unsafe {
        if n.is_null() || CFGetTypeID(n) != CFNumberGetTypeID() {
            return None;
        }
        let mut v: i64 = 0;
        CFNumberGetValue(n, kCFNumberSInt64Type, &mut v as *mut i64 as *mut c_void);
        Some(v)
    }
}

pub fn number_f64(n: CFTypeRef) -> Option<f64> {
    unsafe {
        if n.is_null() || CFGetTypeID(n) != CFNumberGetTypeID() {
            return None;
        }
        let mut v: f64 = 0.0;
        CFNumberGetValue(n, kCFNumberDoubleType, &mut v as *mut f64 as *mut c_void);
        Some(v)
    }
}

pub fn bool_value(b: CFTypeRef) -> Option<bool> {
    unsafe {
        if b.is_null() || CFGetTypeID(b) != CFBooleanGetTypeID() {
            return None;
        }
        Some(CFBooleanGetValue(b) != 0)
    }
}

pub fn num_i64(v: i64) -> Cf {
    unsafe {
        Cf(CFNumberCreate(
            ptr::null(),
            kCFNumberSInt64Type,
            &v as *const i64 as *const c_void,
        ))
    }
}

pub fn array(items: &[Cf]) -> Cf {
    let raw: Vec<CFTypeRef> = items.iter().map(|c| c.0).collect();
    unsafe {
        Cf(CFArrayCreate(
            ptr::null(),
            raw.as_ptr(),
            raw.len() as CFIndex,
            &kCFTypeArrayCallBacks,
        ))
    }
}

/// Iterate a CFArray's elements (borrowed, +0).
pub fn array_items(a: CFTypeRef) -> Vec<CFTypeRef> {
    unsafe {
        if a.is_null() || CFGetTypeID(a) != CFArrayGetTypeID() {
            return vec![];
        }
        let n = CFArrayGetCount(a);
        (0..n).map(|i| CFArrayGetValueAtIndex(a, i)).collect()
    }
}

pub fn dict_get(d: CFTypeRef, key: CFStringRef) -> CFTypeRef {
    unsafe {
        if d.is_null() || CFGetTypeID(d) != CFDictionaryGetTypeID() {
            return ptr::null();
        }
        CFDictionaryGetValue(d, key)
    }
}

pub fn dict_get_str(d: CFTypeRef, key: &str) -> CFTypeRef {
    let k = string(key);
    dict_get(d, k.0)
}
