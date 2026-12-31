//! tinylid's C ABI for Android (JNI shim), iOS (static lib) and WebAssembly. Declared in include/tinylid.h;
//! the summary below uses void* for the model handle.
//!
//! ```c
//! void*  tinylid_load(const uint8_t* model, size_t len);          // NULL on error
//! void   tinylid_free(void* m);
//! uint32_t    tinylid_num_languages(const void* m);
//! const char* tinylid_language(const void* m, uint32_t i);       // NUL-terminated code, e.g. "uk"
//! int32_t tinylid_predict(const void* m, const float* audio, size_t n, uint32_t sample_rate,
//!                         int32_t exact, float* probs_out);     // probs_out[num_languages]; 0 = ok
//! void   tinylid_set_threads(void* m, uint32_t threads);      // before sharing m; std builds only
//! void   tinylid_set_parallel_for(void* m, parallel_for, void* user, uint32_t threads); // the host's pool instead
//! int32_t tinylid_predict_parallel(...);                   // tinylid_predict on those threads
//! int32_t tinylid_detect(const void* m, const float* audio, size_t n, const char* candidates,
//!                        char* lang_out, size_t lang_len, float* p_out); // the one language for tinyasr; 1 = found
//! int32_t tinylid_restrict(const void* m, const float* probs, const char* langs, float* out);
//!                         // probs limited to a comma-separated list of codes ("ru,en"); 0 = ok
//! int32_t tinylid_set_vad(void* m, const uint8_t* silero, size_t len); // before sharing m; 0 = ok
//! int64_t tinylid_speech(const void* m, const float* audio, size_t n, float* out); // speech samples into out[n]
//! int32_t tinylid_log_mel(const void* m, const float* audio, size_t n, uint32_t sample_rate,
//!                         float* out);                     // out[80 * 3000], Whisper/Ear input
//! uint8_t* tinylid_alloc(size_t len); void tinylid_dealloc(uint8_t* p, size_t len);  // wasm only
//! ```

#![allow(unsafe_code)]

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::lid::{Mode, Model};

pub struct Handle {
    model: Model,
    names: Vec<Vec<u8>>, // NUL-terminated language codes
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_load(data: *const u8, len: usize) -> *mut Handle {
    if data.is_null() {
        return core::ptr::null_mut();
    }
    let bytes = unsafe { core::slice::from_raw_parts(data, len) };
    match Model::from_bytes(bytes) {
        Ok(model) => {
            let names = model.languages().iter().map(|l| l.bytes().chain([0]).collect()).collect();
            Box::into_raw(Box::new(Handle { model, names }))
        }
        Err(_) => core::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_free(h: *mut Handle) {
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_num_languages(h: *const Handle) -> u32 {
    unsafe { h.as_ref() }.map_or(0, |h| h.names.len() as u32)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_language(h: *const Handle, i: u32) -> *const u8 {
    unsafe { h.as_ref() }.and_then(|h| h.names.get(i as usize)).map_or(core::ptr::null(), |n| n.as_ptr())
}

/// Lets `tinylid_predict_parallel` use up to `threads` threads (see `Model::set_threads`). Call it before the model is
/// used from more than one thread. No effect without `std`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_set_threads(h: *mut Handle, threads: u32) {
    let Some(h) = (unsafe { h.as_mut() }) else { return };
    #[cfg(feature = "std")]
    h.model.set_threads(threads as usize);
    #[cfg(not(feature = "std"))]
    let _ = (h, threads);
}

/// `tinylid_predict_parallel`'s bigger steps through the host's parallel-for (`threads`: how many it runs at once), as
/// `tinyasr_set_parallel_for` (the same function types: one pool can serve both); NULL: one thread. Call it before
/// the model is used from more than one thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_set_parallel_for(h: *mut Handle, f: Option<crate::ffi::ParallelFor>, user: *mut core::ffi::c_void, threads: u32) {
    let Some(h) = (unsafe { h.as_mut() }) else { return };
    #[cfg(feature = "std")]
    {
        let Some(f) = f else {
            h.model.set_threads(1);
            return;
        };
        let user = User(user);
        h.model.set_parallel_for(threads as usize, move |n, task: &(dyn Fn(usize) + Sync)| {
            unsafe extern "C" fn tramp(ctx: *mut core::ffi::c_void, i: usize) {
                // SAFETY: ctx is the `&task` below, alive until the host's parallel-for returns.
                let task = unsafe { &*(ctx as *const &(dyn Fn(usize) + Sync)) };
                task(i);
            }
            let ctx = &task as *const &(dyn Fn(usize) + Sync) as *mut core::ffi::c_void;
            // SAFETY: the host's function, with its pointer; it returns only when every task has run.
            unsafe { f(user.get(), n, tramp, ctx) };
        });
    }
    #[cfg(not(feature = "std"))]
    let _ = (h, f, user, threads);
}

/// The host's `user` pointer, handed back to its parallel-for from whichever thread runs a step.
#[cfg(feature = "std")]
struct User(*mut core::ffi::c_void);
// SAFETY: the host promises its parallel-for may be called from any thread (tinylid.h).
#[cfg(feature = "std")]
unsafe impl Send for User {}
#[cfg(feature = "std")]
unsafe impl Sync for User {}

#[cfg(feature = "std")]
impl User {
    /// (a method: closures capture the whole wrapper, not its field)
    fn get(&self) -> *mut core::ffi::c_void {
        self.0
    }
}

/// Silero VAD (silero_vad.onnx) for `tinylid_speech` (see `Model::set_vad`). Call it before the model is used from
/// more than one thread. 0, or -1 when the data isn't a Silero VAD v5 / v6 (or a NULL pointer).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_set_vad(h: *mut Handle, data: *const u8, len: usize) -> i32 {
    let Some(h) = (unsafe { h.as_mut() }) else { return -1 };
    if data.is_null() {
        return -1;
    }
    match h.model.set_vad(unsafe { core::slice::from_raw_parts(data, len) }) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Only the speech in mono 16 kHz audio (see `Model::speech`), end to end in `out` (`n` floats at most): how many
/// samples, or -1 without `tinylid_set_vad` (or with a NULL pointer).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_speech(h: *const Handle, audio: *const f32, n: usize, out: *mut f32) -> i64 {
    let Some(h) = (unsafe { h.as_ref() }) else { return -1 };
    if audio.is_null() || out.is_null() {
        return -1;
    }
    let audio = unsafe { core::slice::from_raw_parts(audio, n) };
    let Some(ranges) = h.model.speech_ranges(audio) else { return -1 };
    let out = unsafe { core::slice::from_raw_parts_mut(out, n) };
    let mut at = 0;
    for (s, e) in ranges {
        out[at..at + e - s].copy_from_slice(&audio[s..e]);
        at += e - s;
    }
    at as i64
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_predict(
    h: *const Handle,
    audio: *const f32,
    n: usize,
    sample_rate: u32,
    exact: i32,
    probs_out: *mut f32,
) -> i32 {
    unsafe { predict(h, audio, n, sample_rate, exact, probs_out, false) }
}

/// `tinylid_predict` on the threads `tinylid_set_threads` allows; the same result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_predict_parallel(
    h: *const Handle,
    audio: *const f32,
    n: usize,
    sample_rate: u32,
    exact: i32,
    probs_out: *mut f32,
) -> i32 {
    unsafe { predict(h, audio, n, sample_rate, exact, probs_out, true) }
}

unsafe fn predict(h: *const Handle, audio: *const f32, n: usize, sample_rate: u32, exact: i32, probs_out: *mut f32, parallel: bool) -> i32 {
    let Some(h) = (unsafe { h.as_ref() }) else { return -1 };
    if audio.is_null() || probs_out.is_null() || !(sample_rate == crate::lid::SAMPLE_RATE || crate::lid::RATES.contains(&sample_rate)) {
        return -1;
    }
    let audio = unsafe { core::slice::from_raw_parts(audio, n) };
    let mode = if exact != 0 { Mode::Exact } else { Mode::Fast };
    let probs = if parallel {
        h.model.predict_resampled_parallel(audio, sample_rate, mode)
    } else {
        h.model.predict_resampled(audio, sample_rate, mode)
    };
    unsafe { core::slice::from_raw_parts_mut(probs_out, probs.len()) }.copy_from_slice(&probs);
    0
}

/// `probs` (num_languages values from tinylid_predict) limited to the comma-separated codes in `langs`, as
/// `Model::restrict`: a language outside the list gives its probability to its most likely listed close language
/// (else to `other`). `out` holds num_languages values; `out` may equal `probs`. NULL or empty `langs`: a copy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_restrict(h: *const Handle, probs: *const f32, langs: *const core::ffi::c_char, out: *mut f32) -> i32 {
    let Some(h) = (unsafe { h.as_ref() }) else { return -1 };
    if probs.is_null() || out.is_null() {
        return -1;
    }
    let n = h.names.len();
    let p = unsafe { core::slice::from_raw_parts(probs, n) }.to_vec();
    let list = if langs.is_null() { "" } else { unsafe { core::ffi::CStr::from_ptr(langs) }.to_str().unwrap_or("") };
    let allowed: Vec<&str> = list.split(',').map(str::trim).filter(|c| !c.is_empty()).collect();
    let r = h.model.restrict(&p, &allowed);
    unsafe { core::slice::from_raw_parts_mut(out, n) }.copy_from_slice(&r[..n]);
    0
}

/// The one language of the comma-separated `candidates` spoken in mono 16 kHz audio (see `Model::detect`), for
/// `tinyasr_session_new` / `tinyasr_file_new`: its code, NUL-terminated, in `lang_out` (`lang_len` bytes), its
/// probability in `p_out` (may be NULL). NULL or empty `candidates`: every language of the model. 1: found; 0: no
/// speech, or no candidate the model knows; -1: a NULL pointer, `candidates` not UTF-8, or `lang_out` too small.
/// `lang_out` is an empty string unless 1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_detect(
    h: *const Handle,
    audio: *const f32,
    n: usize,
    candidates: *const core::ffi::c_char,
    lang_out: *mut core::ffi::c_char,
    lang_len: usize,
    p_out: *mut f32,
) -> i32 {
    if lang_out.is_null() || lang_len == 0 {
        return -1;
    }
    unsafe { *lang_out = 0 };
    let Some(h) = (unsafe { h.as_ref() }) else { return -1 };
    if audio.is_null() {
        return -1;
    }
    let audio = unsafe { core::slice::from_raw_parts(audio, n) };
    let list = if candidates.is_null() { Ok("") } else { unsafe { core::ffi::CStr::from_ptr(candidates) }.to_str() };
    let Ok(list) = list else { return -1 };
    let list: Vec<&str> = list.split(',').map(str::trim).filter(|c| !c.is_empty()).collect();
    let Some((lang, p)) = h.model.detect(audio, &list) else { return 0 };
    if lang.len() >= lang_len {
        return -1;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(lang.as_ptr(), lang_out as *mut u8, lang.len());
        *lang_out.add(lang.len()) = 0;
        if !p_out.is_null() {
            *p_out = p;
        }
    }
    1
}

/// Whisper log-mel (n_mels x 3000, channel-major) of the first 30 s, for running Ear-style models.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_log_mel(h: *const Handle, audio: *const f32, n: usize, sample_rate: u32, out: *mut f32) -> i32 {
    let Some(h) = (unsafe { h.as_ref() }) else { return -1 };
    if audio.is_null() || out.is_null() || !(sample_rate == crate::lid::SAMPLE_RATE || crate::lid::RATES.contains(&sample_rate)) {
        return -1;
    }
    let audio = unsafe { core::slice::from_raw_parts(audio, n) };
    let audio = crate::lid::resample(crate::lid::first_30s(audio, sample_rate), sample_rate, crate::lid::SAMPLE_RATE);
    let mel = h.model.log_mel_30s(&audio);
    unsafe { core::slice::from_raw_parts_mut(out, mel.len()) }.copy_from_slice(&mel);
    0
}

/// 16-byte aligned, so a JS host can place f32 audio in wasm memory. NULL if `len` is too large.
/// Native hosts use their own allocator, so these two exist only in wasm builds.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn tinylid_alloc(len: usize) -> *mut u8 {
    match layout(len) {
        Some(l) => unsafe { alloc::alloc::alloc(l) },
        None => core::ptr::null_mut(),
    }
}

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tinylid_dealloc(p: *mut u8, len: usize) {
    if let (false, Some(l)) = (p.is_null(), layout(len)) {
        unsafe { alloc::alloc::dealloc(p, l) };
    }
}

#[cfg(target_arch = "wasm32")]
fn layout(len: usize) -> Option<core::alloc::Layout> {
    core::alloc::Layout::from_size_align(len.max(1), 16).ok()
}
