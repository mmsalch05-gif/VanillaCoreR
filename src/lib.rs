use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
use windows_sys::Win32::System::Memory::{
    VirtualAlloc, VirtualProtect, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
};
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
static mut ORIG_CTIMER_UPDATE: Option<unsafe extern "C" fn()> = None;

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

unsafe extern "C" fn hooked_ctimer_update() {
    if let Some(timer) = TIMER.as_mut() {
        if timer.should_step_physics() {
            if let Some(orig) = ORIG_CTIMER_UPDATE {
                orig();
            }
        }
    } else if let Some(orig) = ORIG_CTIMER_UPDATE {
        orig();
    }
}

/// Устанавливает 5-байтный JMP-хук (x86) с созданием трамплина для вызова оригинала
unsafe fn install_x86_hook(target: usize, detour: usize) -> Option<usize> {
    // Выделяем исполняемую память под трамплин (6 оригинальных байт CTimer::Update + 5 байт JMP)
    let trampoline = VirtualAlloc(
        ptr::null(),
        16,
        MEM_COMMIT | MEM_RESERVE,
        PAGE_EXECUTE_READWRITE,
    ) as usize;

    if trampoline == 0 {
        return None;
    }

    // Пролог CTimer::Update в GTA SA 1.0 US (0x561B10) занимает ровно 6 байт:
    // 51 (push ecx) + A1 64 CB B7 00 (mov eax, [0xB7CB64])
    let stolen_len = 6;
    ptr::copy_nonoverlapping(target as *const u8, trampoline as *mut u8, stolen_len);

    // Прыжок из трамплина обратно в оригинал (target + 6)
    let jmp_back_addr = trampoline + stolen_len;
    let rel_back = ((target + stolen_len) as isize - (jmp_back_addr + 5) as isize) as i32;
    ptr::write_volatile(jmp_back_addr as *mut u8, 0xE9);
    ptr::write_unaligned((jmp_back_addr + 1) as *mut i32, rel_back);

    // Ставим JMP на нашу функцию в начало оригинала
    let mut old_protect = 0;
    if VirtualProtect(
        target as *mut c_void,
        stolen_len,
        PAGE_EXECUTE_READWRITE,
        &mut old_protect,
    ) != 0
    {
        let rel_detour = (detour as isize - (target + 5) as isize) as i32;
        ptr::write_volatile(target as *mut u8, 0xE9);
        ptr::write_unaligned((target + 1) as *mut i32, rel_detour);
        ptr::write_volatile((target + 5) as *mut u8, 0x90); // NOP для выравнивания
        VirtualProtect(target as *mut c_void, stolen_len, old_protect, &mut old_protect);
        Some(trampoline)
    } else {
        None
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
    if let Some(trampoline) =
        install_x86_hook(ADDR_CTIMER_UPDATE, hooked_ctimer_update as usize)
    {
        ORIG_CTIMER_UPDATE = Some(std::mem::transmute(trampoline));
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
