//! Receives everything that is selected in Explorer at once.
//!
//! A plain command in the registry would start one process per selected file. Instead, the
//! registry names this program as a COM server with a drop target: Explorer starts it once and
//! "drops" the whole selection on it.

use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicPtr, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{HANDLE, S_OK};
use windows_sys::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
    CoRevokeClassObject, CoUninitialize, DVASPECT_CONTENT, FORMATETC, REGCLS_SINGLEUSE, STGMEDIUM,
    TYMED_HGLOBAL,
};
use windows_sys::Win32::System::Memory::GlobalLock;
use windows_sys::Win32::System::Ole::{CF_HDROP, DROPEFFECT_COPY};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows_sys::core::{GUID, HRESULT};

use crate::text::{Text, from_ptr};
use crate::ui::Locked;

/// {B3D5C1E4-6F0A-4E57-9C1B-5A8E2F7D9046}
pub const CLASS: GUID = GUID::from_u128(0xb3d5c1e4_6f0a_4e57_9c1b_5a8e2f7d9046);
pub const CLASS_TEXT: &str = "{B3D5C1E4-6F0A-4E57-9C1B-5A8E2F7D9046}";

const UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const CLASS_FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
const DROP_TARGET: GUID = GUID::from_u128(0x00000122_0000_0000_c000_000000000046);

const E_NOINTERFACE: HRESULT = 0x80004002_u32 as i32;

/// Explorer gives up long before this.
const PATIENCE: u32 = 30_000;

static PATHS: Locked<Vec<Text>> = Locked::new(Vec::new());
static RECEIVED: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

type This = *const Object;

/// The class factory and the drop target. Both exist once and as long as the program.
#[repr(C)]
struct Object {
    functions: *const c_void,
    kind: GUID,
}

unsafe impl Sync for Object {}

static FACTORY: Object = Object {
    functions: (&raw const FACTORY_FUNCTIONS).cast(),
    kind: CLASS_FACTORY,
};
static TARGET: Object = Object {
    functions: (&raw const TARGET_FUNCTIONS).cast(),
    kind: DROP_TARGET,
};

/// The first functions of every object.
#[repr(C)]
struct Unknown {
    query_interface: unsafe extern "system" fn(This, *const GUID, *mut This) -> HRESULT,
    add_ref: unsafe extern "system" fn(This) -> u32,
    release: unsafe extern "system" fn(This) -> u32,
}

const OBJECT: Unknown = Unknown {
    query_interface,
    add_ref: count,
    release: count,
};

#[repr(C)]
struct Factory {
    unknown: Unknown,
    create_instance: unsafe extern "system" fn(This, This, *const GUID, *mut This) -> HRESULT,
    lock_server: unsafe extern "system" fn(This) -> HRESULT,
}

static FACTORY_FUNCTIONS: Factory = Factory {
    unknown: OBJECT,
    create_instance,
    lock_server: nothing,
};

type Drop = unsafe extern "system" fn(This, Data, u32, u64, *mut u32) -> HRESULT;

#[repr(C)]
struct Target {
    unknown: Unknown,
    drag_enter: Drop,
    drag_over: unsafe extern "system" fn(This) -> HRESULT,
    drag_leave: unsafe extern "system" fn(This) -> HRESULT,
    drop: Drop,
}

static TARGET_FUNCTIONS: Target = Target {
    unknown: OBJECT,
    drag_enter,
    // Leaves the effect as it is.
    drag_over: nothing,
    drag_leave: nothing,
    drop,
};

unsafe extern "system" fn query_interface(
    this: This,
    wanted: *const GUID,
    result: *mut This,
) -> HRESULT {
    let number = |id: *const GUID| unsafe { id.cast::<u128>().read_unaligned() };
    unsafe {
        let wanted = number(wanted);
        if wanted == number(&UNKNOWN) || wanted == number(&(*this).kind) {
            *result = this;
            S_OK
        } else {
            *result = null();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn count(_: This) -> u32 {
    1
}

unsafe extern "system" fn nothing(_: This) -> HRESULT {
    S_OK
}

unsafe extern "system" fn create_instance(
    _: This,
    _: This,
    id: *const GUID,
    result: *mut This,
) -> HRESULT {
    unsafe { query_interface(&TARGET, id, result) }
}

unsafe extern "system" fn drag_enter(
    _: This,
    _: Data,
    _: u32,
    _: u64,
    effect: *mut u32,
) -> HRESULT {
    unsafe { *effect = DROPEFFECT_COPY };
    S_OK
}

/// Explorer's data object, of which only one function is needed.
#[repr(C)]
struct DataObject {
    unknown: Unknown,
    get_data: GetData,
}
type Data = *const *const DataObject;
type GetData =
    unsafe extern "system" fn(*const c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT;

unsafe extern "system" fn drop(_: This, data: Data, _: u32, _: u64, _: *mut u32) -> HRESULT {
    let format = FORMATETC {
        cfFormat: CF_HDROP,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    unsafe {
        let mut medium: STGMEDIUM = core::mem::zeroed();
        let result = ((**data).get_data)(data.cast(), &format, &mut medium);
        if result == S_OK {
            // A header that starts with its own size, then the paths, then an empty one. The
            // memory is not released, because the program ends when it is done with them.
            let start = GlobalLock(medium.u.hGlobal).cast::<u8>();
            let mut path = start.add(*start.cast::<u32>() as usize).cast::<u16>();
            PATHS.with(|paths| {
                while *path != 0 {
                    let text = from_ptr(path);
                    path = path.add(text.len() + 1);
                    paths.push(text!("~", text));
                }
            });
        }
        SetEvent(RECEIVED.load(Relaxed));
        result
    }
}

/// Waits for Explorer to hand over the selection.
pub fn receive() -> Vec<Text> {
    unsafe {
        let event: HANDLE = CreateEventW(null(), 1, 0, null());
        RECEIVED.store(event, Relaxed);
        // Calls arrive on threads of COM's own, so nothing here can keep Explorer waiting.
        CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
        let mut cookie = 0;
        CoRegisterClassObject(
            &CLASS,
            (&raw const FACTORY).cast_mut().cast(),
            CLSCTX_LOCAL_SERVER,
            REGCLS_SINGLEUSE as u32,
            &mut cookie,
        );
        WaitForSingleObject(event, PATIENCE);
        CoRevokeClassObject(cookie);
        CoUninitialize();
    }
    PATHS.with(core::mem::take)
}
