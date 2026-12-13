//! Windows PerfLib v2 provider for RTSS OverlayEditor.
use anyhow::{bail, Context, Result};
use std::{
    ffi::c_void,
    ptr::{self, NonNull},
};

use super::handle::SafeHandle;
pub use super::rtss_singleton_catalog::METRICS as SINGLETON_METRICS;

pub const UNAVAILABLE_RAW: u64 = 1 << 40;
pub const RTSS_CORRECTION_FORMULA: &str = "x / (1000 * (x < 1099511627776.0))";
pub const SINGLETON_OBJECT: &str = "zen2topMetrics";
pub const KEEPALIVE_SOURCE_NAME: &str = "zen2top PDH keepalive";

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const SINGLETON_PROVIDER: Guid = Guid {
    data1: 0x68d42d12,
    data2: 0x06d9,
    data3: 0x4b3a,
    data4: [0x8a, 0xd7, 0xa2, 0x50, 0xb2, 0x19, 0xf7, 0xd3],
};
const SINGLETON_COUNTERSET: Guid = Guid {
    data1: 0xd2fc5d07,
    data2: 0x690b,
    data3: 0x4ed6,
    data4: [0xa9, 0xe3, 0x90, 0xcf, 0xf0, 0x6b, 0xde, 0x23],
};

#[repr(C)]
struct CountersetInfo {
    counterset_guid: Guid,
    provider_guid: Guid,
    num_counters: u32,
    instance_type: u32,
}

#[repr(C)]
struct CounterInfo {
    id: u32,
    kind: u32,
    attributes: u64,
    size: u32,
    detail_level: u32,
    scale: i32,
    offset: u32,
}

type Handle = *mut c_void;
// SAFETY: Signature matches PERFLIBREQUEST from perflib.h.
type ControlCallback = unsafe extern "system" fn(u32, *mut c_void, u32) -> u32;

// SAFETY: These signatures match the Windows SDK PerfLib v2 APIs.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn PerfStartProvider(
        guid: *mut Guid,
        callback: Option<ControlCallback>,
        handle: *mut Handle,
    ) -> u32;
    fn PerfStopProvider(handle: Handle) -> u32;
    fn PerfSetCounterSetInfo(handle: Handle, template: *mut CountersetInfo, size: u32) -> u32;
    fn PerfCreateInstance(handle: Handle, guid: *const Guid, name: *const u16, id: u32) -> Handle;
    fn PerfDeleteInstance(handle: Handle, instance: Handle) -> u32;
    fn PerfSetULongLongCounterValue(handle: Handle, instance: Handle, id: u32, value: u64) -> u32;
    fn PerfQueryCounterSetRegistrationInfo(
        machine: *const u16,
        guid: *const Guid,
        request: u32,
        language: u32,
        buffer: *mut u8,
        size: u32,
        actual: *mut u32,
    ) -> u32;
}

// SAFETY: These signatures match the Windows SDK kernel32 APIs.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> Handle;
    fn GetLastError() -> u32;
}

fn status(code: u32) -> Result<()> {
    if code != 0 {
        return Err(std::io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn exclusive_guard() -> Result<SafeHandle> {
    let name = wide("Global\\zen2top-rtss-D36E1447-DA8D-48F2-94B9-B5E837CF0C81");
    // SAFETY: Default security attributes and a valid terminated name.
    let raw = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    // SAFETY: GetLastError reads the calling thread's last error.
    let error = unsafe { GetLastError() };
    // SAFETY: A successful CreateMutexW result is owned and closeable.
    let guard = unsafe { SafeHandle::from_raw_owned(raw) }
        .ok_or_else(|| std::io::Error::from_raw_os_error(error as i32))?;
    if error == 183 {
        bail!("another zen2top RTSS publisher is already running");
    }
    Ok(guard)
}

fn encode(value: Option<f64>) -> u64 {
    match value {
        Some(v) if v.is_finite() && v >= 0.0 && (v * 1000.0).round() < (1u64 << 39) as f64 => {
            (v * 1000.0).round() as u64
        }
        _ => UNAVAILABLE_RAW,
    }
}

fn stage_values(values: &[(&str, Option<f64>)]) -> Result<[u64; SINGLETON_COUNT]> {
    let mut desired = [UNAVAILABLE_RAW; SINGLETON_COUNT];
    let mut seen = [false; SINGLETON_COUNT];
    for &(name, value) in values {
        anyhow::ensure!(
            !name.is_empty()
                && name.len() < 1024
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b' ')),
            "invalid RTSS metric name: {name:?}"
        );
        // The singleton schema accepts only exact catalog names. Each has a
        // unique index, so duplicate validation needs no heap-backed set.
        let i = SINGLETON_METRICS
            .iter()
            .position(|&n| n == name)
            .with_context(|| format!("unknown singleton metric {name}"))?;
        anyhow::ensure!(!seen[i], "duplicate RTSS metric name: {name}");
        seen[i] = true;
        desired[i] = encode(value);
    }
    Ok(desired)
}

const SINGLETON_COUNT: usize = SINGLETON_METRICS.len();

#[repr(C)]
struct SingletonTemplate {
    counterset: CountersetInfo,
    counters: [CounterInfo; SINGLETON_COUNT],
}

fn singleton_template() -> SingletonTemplate {
    SingletonTemplate {
        counterset: CountersetInfo {
            counterset_guid: SINGLETON_COUNTERSET,
            provider_guid: SINGLETON_PROVIDER,
            num_counters: SINGLETON_COUNT as u32,
            instance_type: 0, // PERF_COUNTERSET_SINGLE_INSTANCE
        },
        counters: std::array::from_fn(|i| CounterInfo {
            id: (i + 1) as u32,
            kind: 0x00010100,
            attributes: 8,
            size: 8,
            detail_level: 100,
            scale: -3,
            offset: 0,
        }),
    }
}

fn check_singleton_registration() -> Result<()> {
    let mut provider = Guid {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    let mut actual = 0;
    // SAFETY: Local query with a valid GUID and a writable 16-byte output.
    status(unsafe {
        PerfQueryCounterSetRegistrationInfo(
            ptr::null(),
            &SINGLETON_COUNTERSET,
            8,
            0,
            (&mut provider as *mut Guid).cast(),
            16,
            &mut actual,
        )
    })
    .context("register singleton RTSS provider using scripts/rtss/manage.ps1 Install")?;
    anyhow::ensure!(
        actual == 16 && provider == SINGLETON_PROVIDER,
        "unexpected singleton provider registration"
    );
    // PERF_COUNTERSET_REG_INFO is 32 bytes, followed by 48 bytes per counter.
    let mut buf = [0u64; 4 + 6 * SINGLETON_COUNT];
    let size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: The buffer is aligned and writable for exactly size bytes.
    let code = unsafe {
        PerfQueryCounterSetRegistrationInfo(
            ptr::null(),
            &SINGLETON_COUNTERSET,
            1,
            0,
            buf.as_mut_ptr().cast(),
            size,
            &mut actual,
        )
    };
    const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
    if code == ERROR_NOT_ENOUGH_MEMORY {
        anyhow::bail!(
            "singleton RTSS counter schema mismatch (registered {actual} bytes, this zen2top binary expects {size} bytes for {SINGLETON_COUNT} counters); run scripts/rtss/manage.ps1 Upgrade from elevated PowerShell using the matching checkout"
        );
    }
    status(code).context("query singleton counter schema")?;
    anyhow::ensure!(
        actual == size && buf[3] == SINGLETON_COUNT as u64,
        "incompatible singleton counter schema (registered {} counters, expected {SINGLETON_COUNT}); close zen2top and run scripts/rtss/manage.ps1 Upgrade from elevated PowerShell",
        buf[3]
    );
    for (i, counter) in buf[4..].chunks_exact(6).enumerate() {
        anyhow::ensure!(
            counter[0] == (0x00010100u64 << 32 | (i + 1) as u64)
                && counter[2] >> 32 == (-3i32 as u32) as u64,
            "incompatible singleton counter ID {}; run scripts/rtss/manage.ps1 Upgrade from elevated PowerShell",
            i + 1
        );
    }
    Ok(())
}

/// One singleton counterset with fixed counter IDs and no dynamic instance paths.
/// A pre-existing PDH query can bind these names even while zen2top is absent.
pub struct Publisher {
    handle: NonNull<c_void>,
    instance: Option<NonNull<c_void>>,
    previous: [u64; SINGLETON_COUNT],
    _guard: SafeHandle,
}

impl Publisher {
    pub fn new() -> Result<Self> {
        let guard = exclusive_guard()?;
        check_singleton_registration()?;
        let mut guid = SINGLETON_PROVIDER;
        let mut raw = ptr::null_mut();
        // SAFETY: GUID and writable output live for the duration of the call.
        status(unsafe { PerfStartProvider(&mut guid, None, &mut raw) })
            .context("start singleton RTSS provider")?;
        let mut publisher = Self {
            handle: NonNull::new(raw).context("PerfStartProvider returned null")?,
            instance: None,
            previous: [0; SINGLETON_COUNT],
            _guard: guard,
        };
        let mut info = singleton_template();
        // SAFETY: repr(C) header is followed by SINGLETON_COUNT counter descriptors.
        status(unsafe {
            PerfSetCounterSetInfo(
                raw,
                (&mut info as *mut SingletonTemplate).cast(),
                std::mem::size_of::<SingletonTemplate>() as u32,
            )
        })
        .context("set singleton RTSS schema")?;
        let name = [0u16];
        // SAFETY: Provider is live; empty UTF-16 instance name is terminated.
        let instance = unsafe { PerfCreateInstance(raw, &SINGLETON_COUNTERSET, name.as_ptr(), 0) };
        publisher.instance = Some(
            NonNull::new(instance)
                .ok_or_else(std::io::Error::last_os_error)
                .context("create singleton RTSS instance")?,
        );
        publisher.publish(&[])?;
        Ok(publisher)
    }

    pub fn publish(&mut self, values: &[(&str, Option<f64>)]) -> Result<()> {
        let desired = stage_values(values)?;
        let instance = self.instance.context("singleton RTSS instance absent")?;
        for (i, value) in desired.into_iter().enumerate() {
            if self.previous[i] == value {
                continue;
            }
            // SAFETY: Instance is live and ID addresses a registered u64 counter.
            status(unsafe {
                PerfSetULongLongCounterValue(
                    self.handle.as_ptr(),
                    instance.as_ptr(),
                    (i + 1) as u32,
                    value,
                )
            })
            .with_context(|| format!("update singleton metric {}", SINGLETON_METRICS[i]))?;
            self.previous[i] = value;
        }
        Ok(())
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        if let Some(instance) = self.instance {
            // SAFETY: Instance is uniquely owned by this live provider.
            let _ = unsafe { PerfDeleteInstance(self.handle.as_ptr(), instance.as_ptr()) };
        }
        // SAFETY: The provider is uniquely owned and live.
        let _ = unsafe { PerfStopProvider(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn singleton_schema_matches_manifest_ids() {
        let info = singleton_template();
        assert_eq!(
            std::mem::size_of::<SingletonTemplate>(),
            40 + 32 * SINGLETON_COUNT
        );
        assert_eq!(std::mem::offset_of!(SingletonTemplate, counters), 40);
        let manifest = include_str!("../../../../scripts/rtss/zen2top-singleton.man");
        assert!(manifest.contains("instances=\"single\""));
        let counters: Vec<_> = manifest
            .lines()
            .filter(|line| line.trim_start().starts_with("<counter id="))
            .collect();
        assert_eq!(counters.len(), SINGLETON_COUNT);
        for (i, name) in SINGLETON_METRICS.iter().enumerate() {
            assert!(counters[i].contains(&format!("id=\"{}\"", i + 1)));
            assert!(counters[i].contains(&format!("name=\"{name}\"")));
            assert_eq!(info.counters[i].id, (i + 1) as u32);
        }
    }

    #[test]
    fn rtss_encoding_preserves_zero_and_unavailable() {
        assert_eq!(encode(Some(0.0)), 0);
        assert_eq!(encode(Some(2.84)), 2840);
        assert_eq!(encode(None), UNAVAILABLE_RAW);
        for bad in [f64::NAN, f64::INFINITY, -1.0, 1e15] {
            assert_eq!(encode(Some(bad)), UNAVAILABLE_RAW);
        }
    }

    #[test]
    fn rtss_validates_source_names() {
        let name = SINGLETON_METRICS[0];
        let staged = stage_values(&[(name, Some(0.0))]).unwrap();
        assert_eq!(staged[0], 0);
        assert!(staged[1..].iter().all(|&v| v == UNAVAILABLE_RAW));
        assert!(stage_values(&[(name, None), (name, Some(1.0))]).is_err());
        assert!(stage_values(&[("foo", None)]).is_err());
        assert!(stage_values(&[("bad(name)", None)]).is_err());
        assert_eq!(
            stage_values(&[]).unwrap(),
            [UNAVAILABLE_RAW; SINGLETON_COUNT]
        );
    }

    use crate::win32::memory::{
        FormattedCounterValue, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
        PdhGetFormattedCounterValue, PdhOpenQueryW,
    };
    struct Query(Handle);
    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: The query is owned and live.
            let _ = unsafe { PdhCloseQuery(self.0) };
        }
    }

    #[test]
    #[ignore = "requires installed singleton zen2top Windows counter registration"]
    fn rtss_singleton_late_start_restart() {
        let mut raw = ptr::null_mut();
        // SAFETY: Null source selects local live counters; raw is writable.
        assert_eq!(unsafe { PdhOpenQueryW(ptr::null(), 0, &mut raw) }, 0);
        let q = Query(raw);
        let add = |path: &str| {
            let path = wide(path);
            let mut counter = ptr::null_mut();
            // SAFETY: Query is live, path terminated and output writable.
            let code = unsafe { PdhAddEnglishCounterW(q.0, path.as_ptr(), 0, &mut counter) };
            assert_eq!(code, 0);
            assert!(!counter.is_null());
            counter
        };
        let _keepalive = add("\\Memory\\Available Bytes");
        let counters: Vec<_> = SINGLETON_METRICS
            .iter()
            .map(|name| add(&format!("\\{SINGLETON_OBJECT}\\{name}")))
            .collect();
        let expect = |expected: Option<&[u64]>| {
            let start = Instant::now();
            loop {
                // SAFETY: Query and counter handles remain live until q is dropped.
                assert_eq!(unsafe { PdhCollectQueryData(q.0) }, 0);
                let actual: Vec<_> = counters
                    .iter()
                    .map(|&counter| {
                        let mut out = FormattedCounterValue {
                            status: 0,
                            double_value: 0.0,
                        };
                        // SAFETY: Counter is owned by the live query, output matches PDH_FMT_DOUBLE.
                        let code = unsafe {
                            PdhGetFormattedCounterValue(counter, 0x200, ptr::null_mut(), &mut out)
                        };
                        (code == 0 && out.status <= 1).then_some(out.double_value as u64)
                    })
                    .collect();
                let matches = match expected {
                    Some(values) => actual
                        .iter()
                        .zip(values)
                        .all(|(actual, &expected)| *actual == Some(expected)),
                    None => actual.iter().all(Option::is_none),
                };
                if matches {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "PDH: {actual:?}, expected {expected:?}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        expect(None);
        for generation in 1..=2 {
            let mut p = Publisher::new().unwrap();
            assert!(Publisher::new().is_err());
            let values: Vec<_> = SINGLETON_METRICS
                .iter()
                .enumerate()
                .map(|(i, &name)| (name, Some((generation * 100 + i) as f64)))
                .collect();
            p.publish(&values).unwrap();
            let expected: Vec<_> = values.iter().map(|(_, v)| encode(*v)).collect();
            expect(Some(&expected));
            p.publish(&[]).unwrap();
            expect(Some(&[UNAVAILABLE_RAW; SINGLETON_COUNT]));
            p.publish(&values).unwrap();
            expect(Some(&expected));
            drop(p);
            expect(None);
        }
    }
}
