// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine: the espeak-ng library, loaded with dlopen into the helper and called in its synchronous mode (the
//! callback gets the PCM inside `espeak_Synth`; no audio device, no thread, no file written). Chosen over running the
//! `espeak-ng` binary with `--stdout` because the helper's filter forbids exec and new processes (so a flaw in the
//! engine cannot start anything), and a child would have to be given the same limits again; loading at run time means
//! the crate links nothing and builds and tests without espeak-ng. Everything the engine reads is its own data directory.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::sync::Mutex;

use crate::proto::{MAX_PCM, Pcm, Request};

/// What the helper's server needs of an engine; a stand-in in the tests.
pub trait Synth {
    fn render(&mut self, req: &Request) -> Result<Pcm, String>;
}

type Callback = unsafe extern "C" fn(*mut i16, c_int, *mut c_void) -> c_int;
type Initialize = unsafe extern "C" fn(c_int, c_int, *const c_char, c_int) -> c_int;
type SetCallback = unsafe extern "C" fn(Option<Callback>);
type SetVoice = unsafe extern "C" fn(*const c_char) -> c_int;
type SynthFn = unsafe extern "C" fn(*const c_void, usize, c_uint, c_int, c_uint, c_uint, *mut c_uint, *mut c_void) -> c_int;
type Synchronize = unsafe extern "C" fn() -> c_int;

/// espeak_AUDIO_OUTPUT: AUDIO_OUTPUT_SYNCHRONOUS. espeak_POSITION_TYPE: POS_CHARACTER. Flags: espeakCHARS_UTF8.
const SYNCHRONOUS: c_int = 2;
const POS_CHARACTER: c_int = 1;
const CHARS_UTF8: c_uint = 1;

/// The PCM the callback collects (one request at a time: the helper serves one connection at a time), and whether the
/// cap was hit.
static COLLECT: Mutex<(Vec<i16>, bool)> = Mutex::new((Vec::new(), false));

unsafe extern "C" fn collect(wav: *mut i16, n: c_int, _events: *mut c_void) -> c_int {
    if wav.is_null() || n <= 0 {
        return 0;
    }
    let mut c = COLLECT.lock().unwrap_or_else(|e| e.into_inner());
    if c.0.len() + n as usize > MAX_PCM / 2 {
        c.1 = true;
        return 1; // stop synthesising
    }
    // SAFETY: the engine passes `n` valid samples at `wav` for the duration of the call.
    c.0.extend_from_slice(unsafe { std::slice::from_raw_parts(wav, n as usize) });
    0
}

pub struct Espeak {
    rate: u32,
    set_voice: SetVoice,
    synth: SynthFn,
    synchronize: Synchronize,
    voice: String,
    // The library stays loaded for the process's life (never dlclose'd), so the function pointers stay valid.
}

fn sym<T: Copy>(lib: *mut c_void, name: &str) -> Result<T, String> {
    assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    let c = CString::new(name).map_err(|e| e.to_string())?;
    // SAFETY: `lib` is a handle dlopen returned; dlsym only reads it.
    let p = unsafe { libc::dlsym(lib, c.as_ptr()) };
    if p.is_null() {
        return Err(format!("{name} not in the library"));
    }
    // SAFETY: T is a function pointer type of the same size as `p`, and the symbol is that function (espeak's header).
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
}

impl Espeak {
    /// Loads `lib` and initialises the engine (its data under `data`, or the library's compiled-in directory).
    /// Everything that reads files happens here or at a voice's first use; the helper's filter allows reads.
    pub fn open(lib: &str, data: Option<&str>) -> Result<Espeak, String> {
        let l = CString::new(lib).map_err(|e| e.to_string())?;
        // SAFETY: dlopen with a valid C string; the library's own constructors run.
        let h = unsafe { libc::dlopen(l.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if h.is_null() {
            // SAFETY: dlerror returns a C string or null.
            let e = unsafe { libc::dlerror() };
            let why = if e.is_null() { "unknown".into() } else { unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned() };
            return Err(format!("{lib}: {why}"));
        }
        let init: Initialize = sym(h, "espeak_Initialize")?;
        let set_cb: SetCallback = sym(h, "espeak_SetSynthCallback")?;
        let d = data.map(CString::new).transpose().map_err(|e| e.to_string())?;
        // SAFETY: the arguments are espeak_Initialize's (output mode, buffer length 0 = default, data path or null, options).
        let rate = unsafe { init(SYNCHRONOUS, 0, d.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()), 0) };
        if rate <= 0 {
            return Err("espeak_Initialize failed (no data?)".into());
        }
        // SAFETY: `collect` has the callback's signature and lives for the process.
        unsafe { set_cb(Some(collect)) };
        Ok(Espeak { rate: rate as u32, set_voice: sym(h, "espeak_SetVoiceByName")?, synth: sym(h, "espeak_Synth")?, synchronize: sym(h, "espeak_Synchronize")?, voice: String::new() })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }
}

impl Synth for Espeak {
    fn render(&mut self, req: &Request) -> Result<Pcm, String> {
        if self.voice != req.lang {
            let v = CString::new(req.lang.as_str()).map_err(|e| e.to_string())?;
            // SAFETY: a valid C string; returns an espeak_ERROR (0 is EE_OK).
            if unsafe { (self.set_voice)(v.as_ptr()) } != 0 {
                return Err(format!("no voice {}", req.lang));
            }
            self.voice = req.lang.clone();
        }
        let text = CString::new(req.text.as_str()).map_err(|e| e.to_string())?;
        {
            let mut c = COLLECT.lock().unwrap_or_else(|e| e.into_inner());
            *c = (Vec::new(), false);
        }
        // SAFETY: `text` is a NUL-terminated buffer of `len() + 1` bytes; the callback is `collect`.
        let err = unsafe { (self.synth)(text.as_ptr().cast(), text.as_bytes_with_nul().len(), 0, POS_CHARACTER, 0, CHARS_UTF8, std::ptr::null_mut(), std::ptr::null_mut()) };
        // SAFETY: no arguments.
        unsafe { (self.synchronize)() };
        let (samples, capped) = std::mem::take(&mut *COLLECT.lock().unwrap_or_else(|e| e.into_inner()));
        if err != 0 {
            return Err(format!("espeak_Synth failed ({err})"));
        }
        if capped || samples.is_empty() {
            return Err(if capped { "past the PCM cap".into() } else { "no sound".into() });
        }
        Ok(Pcm { rate: self.rate, samples })
    }
}
