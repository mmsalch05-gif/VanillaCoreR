use retour::static_detour;
use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_EXECUTE_READWRITE};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK};

const PHYSICS_TICKRATE_HZ: f64 = 100.0;
const FIXED_DT_SEC: f64 = 1.0 / PHYSICS_TICKRATE_HZ;

const ADDR_CTIMER_UPDATE: usize = 0x561B10;
const ADDR_CTIMER_TIMESTEP: usize = 0xB7CB5C;
const ADDR_CTIMER_TIMESTEP_NON_CLIPPED: usize = 0xB7CB60;
const ADDR_FPS_LIMIT: usize = 0xC1704C;
const ADDR_FRAME_DELAY: usize = 0x53E94C;
const ADDR_HWND: usize = 0xC97C1C;

static INITIALIZED: AtomicBool = AtomicBool::new(false);

static_detour! {
    static HookCTimerUpdate: unsafe extern "C" fn();
}

struct PhysicsTimer {
    freq: i64,
    last_counter: i64,
    accumulator: f64,
}

impl PhysicsTimer {
    unsafe fn new() -> Self {
        let mut freq = 0;
        let mut now = 0;
        QueryPerformanceFrequency(&mut freq);
        QueryPerformanceCounter(&mut now);
        Self {
            freq,
            last_counter: now,
            accumulator: 0.0,
        }
    }

    unsafe fn should_step_physics(&mut self) -> bool {
        let mut now = 0;
        QueryPerformanceCounter(&mut now);
        let delta = (now - self.last_counter) as f64 / self.freq as f64;
        self.last_counter = now;

        self.accumulator += delta.min(0.1);

        if self.accumulator >= FIXED_DT_SEC {
            self.accumulator -= FIXED_DT_SEC;
            let gta_step = (FIXED_DT_SEC * 50.0) as f32;
            ptr::write_volatile(ADDR_CTIMER_TIMESTEP as *mut f32, gta_step);
            ptr::write_volatile(ADDR_CTIMER_TIMESTEP_NON_CLIPPED as *mut f32, gta_step);
            true
        } else {
            false
        }
    }
}

static mut TIMER: Option<PhysicsTimer> = None;

unsafe fn hooked_ctimer_update() {
    if let Some(timer) = TIMER.as_mut() {
        if timer.should_step_physics() {
            HookCTimerUpdate.call();
        }
    } else {
        HookCTimerUpdate.call();
    }
}

unsafe fn patch_bytes(addr: usize, bytes: &[u8]) {
    let mut old_protect = 0;
    let target = addr as *mut c_void;
    if VirtualProtect(target, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old_protect) != 0 {
        ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
        VirtualProtect(target, bytes.len(), old_protect, &mut old_protect);
    }
}

unsafe fn enable_raw_mouse(hwnd: HWND) {
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    RegisterRawInputDevices(&rid, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
}

unsafe fn init_vanilla_core() {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return;
    }

    patch_bytes(ADDR_FRAME_DELAY, &[0x90; 5]);
    ptr::write_volatile(ADDR_FPS_LIMIT as *mut u32, 0);

    TIMER = Some(PhysicsTimer::new());
    let target_fn: unsafe extern "C" fn() = std::mem::transmute(ADDR_CTIMER_UPDATE);
    if let Ok(detour) = HookCTimerUpdate.initialize(target_fn, hooked_ctimer_update) {
        let _ = detour.enable();
    }

    let samp_name = CStr::from_bytes_with_nul_unchecked(b"samp.dll\0");
    for _ in 0..100 {
        let samp_base = GetModuleHandleA(samp_name.as_ptr() as *const u8) as usize;
        if samp_base != 0 {
            patch_bytes(samp_base + 0x9D9D0, &[0x90; 4]);
            patch_bytes(samp_base + 0x655A6, &[0x90; 2]);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let hwnd = ptr::read_volatile(ADDR_HWND as *const HWND);
    if !hwnd.is_null() {
        enable_raw_mouse(hwnd);
    }
}

#[no_mangle]
#[allow(non_snake_case)]
pub extern "system" fn DllMain(
    _hinst_dll: *mut c_void,
    fdw_reason: u32,
    _lpv_reserved: *mut c_void,
) -> i32 {
    if fdw_reason == DLL_PROCESS_ATTACH {
        thread::spawn(|| unsafe {
            init_vanilla_core();
        });
    }
    1
}
