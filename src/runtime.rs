//! The few things the C runtime and the standard library would otherwise bring.

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;
use core::panic::PanicInfo;

use windows_sys::Win32::System::Memory::{
    GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc, HeapFree, HeapReAlloc,
};
use windows_sys::Win32::System::Threading::ExitProcess;

// The compiler emits calls to these on its own; ntdll has them on every system.
#[allow(dead_code)]
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "C" {
    fn memcpy(to: *mut c_void, from: *const c_void, count: usize) -> *mut c_void;
    fn memmove(to: *mut c_void, from: *const c_void, count: usize) -> *mut c_void;
    fn memset(to: *mut c_void, value: i32, count: usize) -> *mut c_void;
    fn memcmp(a: *const c_void, b: *const c_void, count: usize) -> i32;
    fn wcslen(text: *const u16) -> usize;
}

/// The process heap. It aligns to 16 bytes, which is more than anything here asks for.
struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { HeapAlloc(GetProcessHeap(), 0, layout.size()).cast() }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, layout.size()).cast() }
    }
    unsafe fn dealloc(&self, memory: *mut u8, _: Layout) {
        /// Kept out of line, because the compiler puts a call to it everywhere.
        #[inline(never)]
        unsafe fn free(memory: *mut u8) {
            unsafe { HeapFree(GetProcessHeap(), 0, memory.cast()) };
        }
        unsafe { free(memory) }
    }
    unsafe fn realloc(&self, memory: *mut u8, _: Layout, size: usize) -> *mut u8 {
        unsafe { HeapReAlloc(GetProcessHeap(), 0, memory.cast(), size).cast() }
    }
}

/// The name the linker looks for as the entry point.
#[unsafe(no_mangle)]
extern "system" fn mainCRTStartup() -> ! {
    unsafe { ExitProcess(crate::run()) }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    unsafe { ExitProcess(101) }
}
