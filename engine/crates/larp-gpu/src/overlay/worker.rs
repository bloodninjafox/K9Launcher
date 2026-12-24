// The HUD is refreshed a few times per second. Never wait for Windows
// counters, font creation or rasterization on the presentation thread.
use super::{Look, Panel, Picture, raster};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Performance::*;

static GPU: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());

pub(super) fn gpu() -> f32 {
    f32::from_bits(GPU.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Default)]
pub(super) struct Memory {
    pub resident: u64,
    pub ram: Option<(u64, u64)>,
    pub video: Option<([[u64; 4]; 2], u64)>,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

pub(super) fn memory() -> Memory {
    MEMORY.try_lock().ok().and_then(|sample| *sample).unwrap_or_default()
}

fn sample_memory() -> Memory {
    let video = crate::host::host().and_then(|h| h.video_memory_groups()).map(|groups| {
        let target = crate::cardmem::figures().map_or(groups[0][0], |f| f.target());
        (groups, target)
    });
    Memory { resident: crate::host::private_resident(), ram: system_ram(), video }
}

fn system_ram() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the writable structure declares its full size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } == 0 || mem.ullTotalPhys == 0 {
        return None;
    }
    Some((mem.ullTotalPhys.checked_sub(mem.ullAvailPhys)?, mem.ullTotalPhys))
}

struct Load {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    last: Instant,
}

impl Drop for Load {
    fn drop(&mut self) {
        // SAFETY: this worker alone owns the query and its counter.
        unsafe {
            PdhCloseQuery(self.query);
        }
        GPU.store(f32::NAN.to_bits(), Ordering::Relaxed);
    }
}

impl Load {
    fn open() -> Option<Self> {
        use std::ptr::{null, null_mut};
        // SAFETY: the host retains the device. PDH copies the terminated
        // path and owns its counter until PdhCloseQuery.
        unsafe {
            let luid = crate::host::host()?.device.GetAdapterLuid();
            let path: Vec<_> = format!(
                "\\GPU Engine(pid_{}_luid_0x{:08x}_0x{:08x}_phys_0_eng_0_engtype_3D)\\Utilization Percentage\0",
                std::process::id(), luid.HighPart, luid.LowPart
            ).encode_utf16().collect();
            let mut query = null_mut();
            if PdhOpenQueryW(null(), 0, &mut query) != 0 {
                return None;
            }
            let mut s = Self {
                query,
                counter: null_mut(),
                last: Instant::now(),
            };
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut s.counter) != 0 {
                return None;
            }
            PdhCollectQueryData(query);
            Some(s)
        }
    }

    fn sample(&mut self) {
        if self.last.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last = Instant::now();
        let mut v = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: live counter, successful double-valued result only.
        let busy = unsafe {
            if PdhCollectQueryData(self.query) == 0
                && PdhGetFormattedCounterValue(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    std::ptr::null_mut(),
                    &mut v,
                ) == 0
                && matches!(v.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA)
            {
                (v.Anonymous.doubleValue as f32).clamp(0.0, 100.0)
            } else {
                f32::NAN
            }
        };
        GPU.store(busy.to_bits(), Ordering::Relaxed);
    }
}

type Job = (u64, Panel, Look);
static READY: Mutex<Option<(u64, Picture, Look)>> = Mutex::new(None);

fn start() -> Option<mpsc::SyncSender<Job>> {
    let (tx, rx) = mpsc::sync_channel::<Job>(1);
    std::thread::Builder::new()
        .name("F9".into())
        .spawn(move || {
            while let Ok(mut job) = rx.recv() {
                let mut load = None;
                let mut last_ram: Option<Instant> = None;
                loop {
                    let (id, panel, look) = job;
                    let pixels = raster(&panel, look);
                    *READY.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, pixels, look));
                    if last_ram.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                        let sample = sample_memory();
                        *MEMORY.lock().unwrap_or_else(|e| e.into_inner()) = Some(sample);
                        last_ram = Some(Instant::now());
                    }
                    if let Some(counter) = load.get_or_insert_with(Load::open) {
                        counter.sample();
                    }
                    // An idle HUD releases its PDH query and waits without polling.
                    let Ok(next) = rx.recv_timeout(Duration::from_secs(2)) else {
                        break;
                    };
                    job = next;
                }
                *MEMORY.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        })
        .ok()?;
    Some(tx)
}

pub(super) fn picture(
    id: u64,
    panel: &Panel,
    look: Look,
    requested: &mut u64,
) -> Option<(u64, Picture, Look)> {
    static TX: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    if let Some(sender) = TX.get_or_init(start) {
        if *requested != id {
            match sender.try_send((id, panel.clone(), look)) {
                Ok(()) => *requested = id,
                Err(mpsc::TrySendError::Full(_)) => return None,
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Some((id, raster(panel, look), look));
                }
            }
        }
        let ready = READY.try_lock().ok()?.take()?;
        // A result from before a toggle, resize or newer sample is stale.
        if ready.0 != id || ready.2 != look {
            if ready.0 == id {
                *requested = 0;
            }
            return None;
        }
        *requested = 0;
        Some(ready)
    } else {
        Some((id, raster(panel, look), look))
    }
}
