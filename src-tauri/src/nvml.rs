//! Optional NVIDIA driver interface. The standard driver exports these stable C entrypoints.
//! The library and its function pointers only live on the telemetry thread.
use crate::telemetry::GpuSnapshot;
use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use std::ffi::{c_char, c_void};

type Device = *mut c_void;
type Init = unsafe extern "C" fn() -> i32;
type GetHandle = unsafe extern "C" fn(u32, *mut Device) -> i32;
type GetName = unsafe extern "C" fn(Device, *mut c_char, u32) -> i32;
type Util = unsafe extern "C" fn(Device, *mut Utilization) -> i32;
type Temp = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
type Mem = unsafe extern "C" fn(Device, *mut Memory) -> i32;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

// v2 reports reserved memory separately so the displayed usage matches nvidia-smi.
#[repr(C)]
#[derive(Default)]
struct Memory {
    version: u32,
    total: u64,
    reserved: u64,
    free: u64,
    used: u64,
}

pub struct Nvml {
    _lib: Library,
    shutdown: Init,
    handle: Device,
    name: String,
    utilization: Util,
    temperature: Temp,
    memory: Mem,
}

impl Nvml {
    pub fn open() -> Option<Self> {
        // Never load an application-local or working-directory DLL. Resolve every
        // symbol before initialization so every successful init has exactly one shutdown.
        unsafe {
            let lib = Library::load_with_flags("nvml.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let init = *lib.get::<Init>(b"nvmlInit_v2\0").ok()?;
            let get = *lib
                .get::<GetHandle>(b"nvmlDeviceGetHandleByIndex_v2\0")
                .ok()?;
            let name = *lib.get::<GetName>(b"nvmlDeviceGetName\0").ok()?;
            let shutdown = *lib.get::<Init>(b"nvmlShutdown\0").ok()?;
            let utilization = *lib.get::<Util>(b"nvmlDeviceGetUtilizationRates\0").ok()?;
            let temperature = *lib.get::<Temp>(b"nvmlDeviceGetTemperature\0").ok()?;
            let memory = *lib.get::<Mem>(b"nvmlDeviceGetMemoryInfo_v2\0").ok()?;
            if init() != 0 {
                return None;
            }
            let mut nv = Self {
                _lib: lib,
                handle: std::ptr::null_mut(),
                name: String::new(),
                shutdown,
                utilization,
                temperature,
                memory,
            };
            let mut buf = [0u8; 128];
            if get(0, &mut nv.handle) != 0
                || nv.handle.is_null()
                || name(nv.handle, buf.as_mut_ptr().cast(), buf.len() as u32) != 0
            {
                return None;
            }
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            nv.name = String::from_utf8_lossy(&buf[..len]).into_owned();
            Some(nv)
        }
    }

    pub fn read(&self) -> Option<GpuSnapshot> {
        let mut util = Utilization::default();
        let mut temp = 0;
        let mut mem = Memory {
            version: std::mem::size_of::<Memory>() as u32 | (2 << 24),
            ..Default::default()
        };
        // The handle is owned by this initialized NVML session. All output
        // buffers are typed, live and exclusively borrowed for each call.
        unsafe {
            if (self.utilization)(self.handle, &mut util) != 0
                || (self.temperature)(self.handle, 0, &mut temp) != 0
                || (self.memory)(self.handle, &mut mem) != 0
            {
                return None;
            }
        }
        Some(GpuSnapshot {
            name: self.name.clone(),
            util: util.gpu as f32,
            temp: temp as f32,
            mem_used_mb: (mem.used / 1_048_576) as f32,
            mem_total_mb: (mem.total / 1_048_576) as f32,
            source: "NVML",
        })
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
        }
    }
}
