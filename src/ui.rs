//! Messages, the progress window and the password prompt.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows_sys::Win32::Globalization::{CP_UTF8, WideCharToMultiByte};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    AcquireSRWLockExclusive, CONDITION_VARIABLE, CONDITION_VARIABLE_INIT, CreateThread, INFINITE,
    ReleaseSRWLockExclusive, SRWLOCK, SRWLOCK_INIT, SleepConditionVariableSRW,
    WaitForMultipleObjects, WaitForSingleObject, WakeAllConditionVariable,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{GUID, HRESULT};
use windows_sys::w;

use crate::text::{Text, number};

/// Quick jobs never get to see a window.
const PATIENCE: u32 = 360;

/// Set by the Cancel button, and by anything else that ends the job early.
static STOP: AtomicBool = AtomicBool::new(false);
pub static DONE: AtomicU64 = AtomicU64::new(0);
pub static TOTAL: AtomicU64 = AtomicU64::new(0);

/// A value that only one thread at a time gets to see.
pub struct Locked<T> {
    lock: UnsafeCell<SRWLOCK>,
    changed: UnsafeCell<CONDITION_VARIABLE>,
    value: UnsafeCell<T>,
}

unsafe impl<T> Sync for Locked<T> {}

impl<T> Locked<T> {
    pub const fn new(value: T) -> Self {
        Locked {
            lock: UnsafeCell::new(SRWLOCK_INIT),
            changed: UnsafeCell::new(CONDITION_VARIABLE_INIT),
            value: UnsafeCell::new(value),
        }
    }

    pub fn with<R>(&self, action: impl FnOnce(&mut T) -> R) -> R {
        self.when(|_| true, action)
    }

    /// Waits until the value is ready, or the job is to stop.
    pub fn when<R>(&self, ready: impl Fn(&T) -> bool, action: impl FnOnce(&mut T) -> R) -> R {
        unsafe {
            AcquireSRWLockExclusive(self.lock.get());
            while !ready(&*self.value.get()) && !stopped() {
                // Looks up from time to time, because nobody wakes it when the job stops.
                SleepConditionVariableSRW(self.changed.get(), self.lock.get(), 100, 0);
            }
            let result = action(&mut *self.value.get());
            ReleaseSRWLockExclusive(self.lock.get());
            WakeAllConditionVariable(self.changed.get());
            result
        }
    }
}

/// Held while a question is on the screen, so that they come one at a time.
static QUESTION: Locked<()> = Locked::new(());
/// The file that is being worked on, for the progress window.
static CURRENT: Locked<Option<Text>> = Locked::new(None);
static WARNINGS: Locked<(usize, Option<Text>)> = Locked::new((0, None));

pub fn stop() {
    STOP.store(true, Relaxed);
}

pub fn stopped() -> bool {
    STOP.load(Relaxed)
}

pub fn working_on(name: &[u16]) {
    CURRENT.with(|current| *current = Some(text!("~", name)));
}

/// Remembers something that went wrong but does not end the job.
#[inline(never)]
pub fn warn(name: &[u16], problem: Text) {
    WARNINGS.with(|(count, all)| {
        *count += 1;
        if *count <= 15 {
            let before = all.as_deref().unwrap_or_default();
            *all = Some(text!("~\n~: ~", before, name, problem));
        }
    });
}

/// Returns and forgets what `warn` collected.
fn warnings() -> Text {
    let (count, all) = WARNINGS.with(core::mem::take);
    let more = if count > 15 {
        "\n~\n... and ~ more"
    } else if count > 0 {
        "\n~"
    } else {
        ""
    };
    text!(
        more,
        all.as_deref().unwrap_or_default(),
        number(count.wrapping_sub(15))
    )
}

#[inline(never)]
pub fn message(text: Text, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe {
        MessageBoxW(
            null_mut(),
            text.z(),
            w!("Compresser"),
            style | MB_SETFOREGROUND,
        )
    }
}

pub fn fail(error: Text) -> bool {
    message(error, MB_ICONERROR);
    false
}

/// Asks something in the middle of a job.
pub fn ask<R>(question: impl FnOnce() -> R) -> R {
    QUESTION.with(|_| question())
}

const TITLE: i32 = 101;
const INPUT: i32 = 102;

/// Asks for a password. `None` if the user would rather not.
pub fn password(title: Text) -> Option<Vec<u8>> {
    let mut password = alloc::vec![0; 1024];
    let mut state = (title.z(), password.as_mut_ptr());
    let answer = unsafe {
        DialogBoxParamW(
            GetModuleHandleW(null()),
            1 as _,
            null_mut(),
            Some(password_dialog),
            &raw mut state as LPARAM,
        )
    };
    (answer == IDOK as isize).then_some(password)
}

unsafe extern "system" fn password_dialog(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    unsafe {
        if message == WM_INITDIALOG {
            let (title, password) = *(lparam as *const (*const u16, *mut u8));
            SetWindowLongPtrW(window, GWLP_USERDATA, password as isize);
            SetDlgItemTextW(window, TITLE, title);
            SetForegroundWindow(window);
            return 1;
        }
        if message == WM_COMMAND && (wparam == IDOK as usize || wparam == IDCANCEL as usize) {
            let password = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut u8;
            let mut text = [0; 256];
            GetDlgItemTextW(window, INPUT, text.as_mut_ptr(), 256);
            let text = text.as_ptr();
            WideCharToMultiByte(CP_UTF8, 0, text, -1, password, 1024, null(), null_mut());
            EndDialog(window, wparam as isize);
        }
        0
    }
}

/// Windows' own progress window. It runs on a thread of its own.
#[repr(C)]
struct Progress {
    unknown: [usize; 2],
    release: unsafe extern "system" fn(Window) -> u32,
    start: unsafe extern "system" fn(Window, HWND, *const c_void, u32, *const c_void) -> HRESULT,
    stop: unsafe extern "system" fn(Window) -> HRESULT,
    set_title: unsafe extern "system" fn(Window, *const u16) -> HRESULT,
    set_animation: usize,
    cancelled: unsafe extern "system" fn(Window) -> i32,
    set_progress: usize,
    set_progress64: unsafe extern "system" fn(Window, u64, u64) -> HRESULT,
    set_line: unsafe extern "system" fn(Window, u32, *const u16, i32, *const c_void) -> HRESULT,
}
type Window = *const *const Progress;

const PROGRESS_CLASS: GUID = GUID::from_u128(0xf8383852_fcd3_11d1_a6b9_006097df5bd4);
const PROGRESS: GUID = GUID::from_u128(0xebbc7c04_315e_11d2_b62f_006097df5bd4);
/// Shows how much time remains.
const PROGDLG_AUTOTIME: u32 = 2;

unsafe fn show_progress(thread: HANDLE, title: &Text) {
    unsafe {
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let mut window: Window = null();
        CoCreateInstance(
            &PROGRESS_CLASS,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &PROGRESS,
            (&raw mut window).cast(),
        );
        if window.is_null() {
            return;
        }
        let functions = &**window;
        (functions.set_title)(window, w!("Compresser"));
        (functions.set_line)(window, 1, title.z(), 0, null());
        (functions.start)(window, null_mut(), null(), PROGDLG_AUTOTIME, null());
        while WaitForSingleObject(thread, 100) != 0 {
            (functions.set_progress64)(window, DONE.load(Relaxed), TOTAL.load(Relaxed));
            if let Some(name) = CURRENT.with(Option::take) {
                (functions.set_line)(window, 2, name.z(), 1, null());
            }
            if (functions.cancelled)(window) != 0 {
                stop();
            }
        }
        (functions.stop)(window);
        (functions.release)(window);
    }
}

/// Something to do that may fail.
type Work<'a> = &'a mut dyn FnMut() -> Result<(), Text>;

unsafe extern "system" fn job(job: *mut c_void) -> u32 {
    let (work, result) = unsafe { &mut *job.cast::<(Work, Result<(), Text>)>() };
    *result = work();
    0
}

/// Runs `work` on another thread, with a progress window if it takes longer than a moment.
/// Returns whether it was finished, after telling the user about an error, or about warnings.
#[inline(never)]
pub fn run(title: Text, header: &str, work: Work) -> bool {
    DONE.store(0, Relaxed);
    let mut state: (Work, Result<(), Text>) = (work, Ok(()));
    unsafe {
        let state = (&raw mut state).cast();
        let thread = CreateThread(null(), 0, Some(job), state, 0, null_mut());
        if WaitForSingleObject(thread, PATIENCE) != 0 {
            // Not in front of a question that is already there.
            ask(|| ());
            show_progress(thread, &title);
        }
        WaitForSingleObject(thread, INFINITE);
        CloseHandle(thread);
    }
    let stopped = STOP.swap(false, Relaxed);
    let warnings = warnings();
    if let Err(error) = state.1 {
        return fail(text!("~~", error, warnings));
    }
    if !stopped && !warnings.is_empty() {
        message(text!("~~", text!(header), warnings), MB_ICONWARNING);
    }
    !stopped
}

/// Runs `work` on `count` threads at once, but at most 64, and waits for all of them.
pub fn parallel(count: usize, work: &(dyn Fn() + Sync)) {
    unsafe extern "system" fn start(work: *mut c_void) -> u32 {
        unsafe { (*work.cast::<&(dyn Fn() + Sync)>())() };
        0
    }
    let mut threads = [null_mut(); 64];
    let mut started = 0;
    unsafe {
        for thread in threads.iter_mut().take(count) {
            *thread = CreateThread(
                null(),
                0,
                Some(start),
                (&raw const work).cast(),
                0,
                null_mut(),
            );
            started += 1;
        }
        WaitForMultipleObjects(started, threads.as_ptr(), 1, INFINITE);
    }
}
