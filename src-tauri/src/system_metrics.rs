//! Windows counters sampled together by the existing on-demand telemetry worker.
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::{
    Foundation::FILETIME,
    NetworkManagement::{
        IpHelper::{FreeMibTable, GetIfTable2},
        Ndis::IfOperStatusUp,
    },
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        Performance::*,
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{GetActiveProcessorCount, GetActiveProcessorGroupCount, GetSystemTimes},
    },
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capacity {
    pub used: f64,
    pub total: f64,
    pub percent: f64,
}

impl Capacity {
    fn new(total: u64, available: u64) -> Option<Self> {
        if total == 0 {
            return None;
        }
        let used = total.checked_sub(available)? as f64;
        Some(Self {
            used: used / 1073741824.,
            total: total as f64 / 1073741824.,
            percent: 100. * used / total as f64,
        })
    }
}

fn memory() -> Option<Capacity> {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the size field and writable buffer match the Windows structure.
    unsafe { GlobalMemoryStatusEx(&mut m).ok()? };
    Capacity::new(m.ullTotalPhys, m.ullAvailPhys)
}

fn system_drive() -> Option<Capacity> {
    let (mut total, mut available) = (0, 0);
    // Use caller-visible capacity and free space from the same volume and quota.
    unsafe { GetDiskFreeSpaceExW(w!("C:\\"), Some(&mut available), Some(&mut total), None).ok()? };
    Capacity::new(total, available)
}

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

impl CpuTimes {
    fn read() -> Option<Self> {
        let (mut idle, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: all three output buffers are distinct and live for the call.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        // Kernel time already includes idle time.
        Some(Self {
            idle: ticks(idle),
            total: ticks(kernel) + ticks(user),
        })
    }

    fn usage(self, old: Self) -> Option<f64> {
        let total = self.total.checked_sub(old.total)?;
        let idle = self.idle.checked_sub(old.idle)?;
        if total == 0 {
            return None;
        }
        Some(100. * total.checked_sub(idle)? as f64 / total as f64)
    }
}

// One query for every logical processor. The performance ratio includes boost.
struct Frequency {
    query: isize,
    counters: Vec<(isize, f64)>,
}

impl Frequency {
    fn open() -> Option<Self> {
        let cpus = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor")
            .ok()?;
        let mut handle = 0;
        // SAFETY: PDH owns the counters until the query is closed in Drop.
        unsafe {
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut handle) != 0 {
                return None;
            }
            let mut q = Self {
                query: handle,
                counters: Vec::new(),
            };
            let mut index = 0;
            for group in 0..GetActiveProcessorGroupCount() {
                for core in 0..GetActiveProcessorCount(group) {
                    let path = HSTRING::from(format!(
                        r"\Processor Information({group},{core})\% Processor Performance"
                    ));
                    let mhz = cpus
                        .open_subkey(index.to_string())
                        .ok()?
                        .get_value::<u32, _>("~MHz")
                        .ok()?;
                    let mut counter = 0;
                    if mhz == 0 || PdhAddEnglishCounterW(handle, &path, 0, &mut counter) != 0 {
                        return None;
                    }
                    q.counters.push((counter, mhz as f64));
                    index += 1;
                }
            }
            Some(q)
        }
    }

    fn sample(&self) -> Option<f64> {
        // windows 0.58 omits PDH_FMT_NOCAP100. Without it, boost is capped at 100%.
        const NO_CAP: u32 = 0x8000;
        let mut sum = 0.;
        let mut count = 0;
        // SAFETY: each live counter belongs to this query; only read the double on success.
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            for &(counter, nominal) in &self.counters {
                let mut sample = PDH_FMT_COUNTERVALUE::default();
                if PdhGetFormattedCounterValue(
                    counter,
                    PDH_FMT(PDH_FMT_DOUBLE.0 | NO_CAP),
                    None,
                    &mut sample,
                ) != 0
                    || !matches!(
                        sample.CStatus,
                        PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                    )
                {
                    continue;
                }
                let ratio = sample.Anonymous.doubleValue;
                if ratio.is_finite() && ratio > 0. {
                    sum += nominal * ratio / 100.;
                    count += 1;
                }
            }
        }
        (count > 0).then(|| sum / f64::from(count))
    }
}

impl Drop for Frequency {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

type Traffic = HashMap<u64, (u64, u64)>;

fn physical(flags: u8) -> bool {
    // MIB_IF_ROW2 flags: HardwareInterface, FilterInterface.
    flags & 0b11 == 0b01
}

fn traffic() -> Option<Traffic> {
    let mut table = std::ptr::null_mut();
    let mut counters = Traffic::new();
    // SAFETY: GetIfTable2 returns NumEntries contiguous rows. Copy only scalar
    // values and release the Windows allocation before returning.
    unsafe {
        GetIfTable2(&mut table).ok().ok()?;
        if table.is_null() {
            return None;
        }
        let rows = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table)
                .cast::<windows::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2>(),
            (*table).NumEntries as usize,
        );
        for row in rows {
            if row.OperStatus == IfOperStatusUp
                && physical(row.InterfaceAndOperStatusFlags._bitfield)
            {
                counters.insert(row.InterfaceLuid.Value, (row.InOctets, row.OutOctets));
            }
        }
        FreeMibTable(table.cast());
    }
    Some(counters)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    pub down: f64,
    pub up: f64,
}

fn rates(old: &Traffic, new: &Traffic, elapsed: Duration) -> Option<Rates> {
    if new.is_empty() || old.len() != new.len() || elapsed.is_zero() {
        return None;
    }
    let (mut down, mut up) = (0., 0.);
    for (id, &(rx, tx)) in new {
        let &(prev_rx, prev_tx) = old.get(id)?;
        down += rx.checked_sub(prev_rx)? as f64;
        up += tx.checked_sub(prev_tx)? as f64;
    }
    let scale = elapsed.as_secs_f64() * 1048576.;
    Some(Rates {
        down: down / scale,
        up: up / scale,
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics {
    pub cpu: Option<f64>,
    pub mhz: Option<f64>,
    pub memory: Option<Capacity>,
    pub disk: Option<Capacity>,
    pub network: Option<Rates>,
}

pub struct Sampler {
    frequency: Option<Frequency>,
    previous: Option<(Instant, Option<CpuTimes>, Option<Traffic>)>,
    disk: Option<(Instant, Option<Capacity>)>,
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            frequency: Frequency::open(),
            previous: None,
            disk: None,
        }
    }

    pub fn sample(&mut self) -> Metrics {
        let now = Instant::now();
        let cpu = CpuTimes::read();
        let mhz = self.frequency.as_ref().and_then(Frequency::sample);
        let net = traffic();
        let disk = match self.disk {
            Some((at, value)) if at.elapsed() < Duration::from_secs(5) => value,
            _ => {
                let value = system_drive();
                self.disk = Some((now, value));
                value
            }
        };
        let mut result = Metrics {
            memory: memory(),
            disk,
            ..Default::default()
        };
        if let Some((at, old_cpu, old_net)) = &self.previous {
            let dt = now.duration_since(*at);
            if (Duration::from_millis(250)..=Duration::from_secs(5)).contains(&dt) {
                result.cpu = cpu.zip(*old_cpu).and_then(|(cur, prev)| cur.usage(prev));
                result.mhz = mhz;
                result.network = old_net
                    .as_ref()
                    .zip(net.as_ref())
                    .and_then(|(a, b)| rates(a, b, dt));
            }
        }
        self.previous = Some((now, cpu, net));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_busy_idle_and_counter_resets() {
        let first = CpuTimes {
            idle: 50,
            total: 100,
        };
        let usage = |idle, total| CpuTimes { idle, total }.usage(first);
        assert_eq!(usage(125, 200), Some(25.));
        assert_eq!(usage(50, 200), Some(100.));
        assert_eq!(usage(150, 200), Some(0.));
        assert_eq!(usage(50, 100), None);
        assert_eq!(usage(40, 200), None);
        assert_eq!(usage(180, 200), None);
    }

    #[test]
    fn capacity_uses_available_bytes_and_binary_units() {
        let gib = 1u64 << 30;
        let v = Capacity::new(16 * gib, 2 * gib).unwrap();
        assert_eq!((v.used, v.total, v.percent), (14., 16., 87.5));
        assert!(Capacity::new(0, 0).is_none());
        assert!(Capacity::new(100, 101).is_none());
    }

    #[test]
    fn exclude_filters_and_reset_rates_when_adapters_change() {
        assert!(physical(5));
        assert!(!physical(0) && !physical(3) && !physical(4));
        let t = Duration::from_secs(2);
        let old = Traffic::from([(1, (5, 10)), (2, (400, 10))]);
        let new = Traffic::from([(1, (1048581, 10)), (2, (1048976, 524298))]);
        assert_eq!(rates(&old, &new, t), Some(Rates { down: 1., up: 0.25 }));
        assert_eq!(rates(&new, &old, t), None);
        assert_eq!(
            rates(&new, &Traffic::from([(3, (5, 10)), (2, (400, 10))]), t),
            None
        );
        assert_eq!(rates(&new, &new, t), Some(Rates { down: 0., up: 0. }));
        assert_eq!(rates(&new, &new, Duration::ZERO), None);
    }

    #[test]
    fn first_and_stale_samples_need_a_baseline() {
        let mut sampler = Sampler::new();
        let first = sampler.sample();
        assert!(first.cpu.is_none() && first.network.is_none() && first.mhz.is_none());
        sampler.previous.as_mut().unwrap().0 -= Duration::from_secs(10);
        let next = sampler.sample();
        assert!(next.cpu.is_none() && next.network.is_none() && next.mhz.is_none());
    }

    #[test]
    #[ignore = "requires Windows performance counters and a connected physical adapter"]
    fn live_system_readings() {
        let mut sampler = Sampler::new();
        println!(
            "logical processors={} physical adapters={}",
            sampler.frequency.as_ref().unwrap().counters.len(),
            traffic().unwrap().len()
        );
        sampler.sample();
        for _ in 0..6 {
            std::thread::sleep(Duration::from_secs(1));
            let m = sampler.sample();
            println!(
                "{} CPU={:.1}% MHz={:.0} RAM={:.2}/{:.2} C={:.2}/{:.2} up={:.1} down={:.1}",
                chrono::Local::now().format("%H:%M:%S%.3f"),
                m.cpu.unwrap(),
                m.mhz.unwrap(),
                m.memory.unwrap().used,
                m.memory.unwrap().total,
                m.disk.unwrap().used,
                m.disk.unwrap().total,
                m.network.unwrap().up * 1024.,
                m.network.unwrap().down * 1024.
            );
            assert!((0.0..=100.).contains(&m.cpu.unwrap()));
        }
    }
}
