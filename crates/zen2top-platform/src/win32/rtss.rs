//! Windows PerfLib v2 provider for RTSS OverlayEditor.
use anyhow::{bail, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    ptr::{self, NonNull},
};

use super::handle::SafeHandle;

pub const UNAVAILABLE_RAW: u64 = 1 << 40;
pub const RTSS_CORRECTION_FORMULA: &str = "x / (1000 * (x < 1099511627776.0))";

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const PROVIDER: Guid = Guid {
    data1: 0xd36e1447,
    data2: 0xda8d,
    data3: 0x48f2,
    data4: [0x94, 0xb9, 0xb5, 0xe8, 0x37, 0xcf, 0x0c, 0x81],
};
const COUNTERSET: Guid = Guid {
    data1: 0x8276dc2f,
    data2: 0xf8b7,
    data3: 0x4f86,
    data4: [0x94, 0x83, 0xd3, 0x9c, 0xf2, 0xd0, 0x5c, 0x51],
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

#[repr(C)]
struct Template {
    counterset: CountersetInfo,
    counter: CounterInfo,
}

fn template() -> Template {
    Template {
        counterset: CountersetInfo {
            counterset_guid: COUNTERSET,
            provider_guid: PROVIDER,
            num_counters: 1,
            instance_type: 2,
        },
        counter: CounterInfo {
            id: 1,
            kind: 0x00010100,
            attributes: 8,
            size: 8,
            detail_level: 100,
            scale: -3,
            offset: 0,
        },
    }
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

fn check_registration() -> Result<()> {
    let mut provider = Guid {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    let mut actual = 0;
    // SAFETY: Local machine, valid GUID, writable output with its exact size.
    status(unsafe { PerfQueryCounterSetRegistrationInfo(ptr::null(), &COUNTERSET, 8, 0,
        (&mut provider as *mut Guid).cast(), 16, &mut actual) })
        .context("zen2top counter provider is not registered; run scripts/rtss/manage.ps1 Install as administrator")?;
    anyhow::ensure!(
        actual == 16 && provider == PROVIDER,
        "unexpected RTSS provider registration"
    );
    let mut buf = [0u64; 10];
    // SAFETY: The aligned 80-byte buffer and size output are writable for the call.
    status(unsafe {
        PerfQueryCounterSetRegistrationInfo(
            ptr::null(),
            &COUNTERSET,
            1,
            0,
            buf.as_mut_ptr().cast(),
            80,
            &mut actual,
        )
    })
    .context("query zen2top counter schema")?;
    anyhow::ensure!(
        actual == 80
            && buf[3] == (2u64 << 32 | 1)
            && buf[4] == (0x00010100u64 << 32 | 1)
            && buf[6] >> 32 == (-3i32 as u32) as u64,
        "incompatible zen2top counter schema; reinstall provider"
    );
    Ok(())
}

fn encode(value: Option<f64>) -> u64 {
    match value {
        Some(v) if v.is_finite() && v >= 0.0 && (v * 1000.0).round() < (1u64 << 39) as f64 => {
            (v * 1000.0).round() as u64
        }
        _ => UNAVAILABLE_RAW,
    }
}

fn validate(values: &[(&str, Option<f64>)]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for (name, _) in values {
        anyhow::ensure!(
            !name.is_empty()
                && name.len() < 1024
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b' ')),
            "invalid RTSS instance name: {name:?}"
        );
        anyhow::ensure!(
            seen.insert(name.to_ascii_lowercase()),
            "duplicate RTSS instance name: {name}"
        );
    }
    Ok(())
}

/// Owns the PerfLib provider and all registered instances for its lifetime.
/// Keep even unavailable sources registered: PDH can cache missing instance
/// names indefinitely. The reserved raw marker is converted to N/A by RTSS.
pub struct Publisher {
    handle: NonNull<c_void>,
    instances: BTreeMap<String, (NonNull<c_void>, u64)>,
    next_id: u32,
    _guard: SafeHandle,
}

impl Publisher {
    pub fn new() -> Result<Self> {
        let guard = exclusive_guard()?;
        check_registration()?;
        let mut guid = PROVIDER;
        let mut raw = ptr::null_mut();
        // SAFETY: GUID and handle output live for the duration of the call.
        status(unsafe { PerfStartProvider(&mut guid, None, &mut raw) })
            .context("start zen2top PerfLib provider")?;
        let publisher = Self {
            handle: NonNull::new(raw).context("PerfStartProvider returned null")?,
            instances: BTreeMap::new(),
            next_id: 1,
            _guard: guard,
        };
        let mut info = template();
        // SAFETY: repr(C) template contains header followed by one counter descriptor.
        status(unsafe {
            PerfSetCounterSetInfo(
                raw,
                (&mut info as *mut Template).cast(),
                std::mem::size_of::<Template>() as u32,
            )
        })
        .context("set zen2top counter schema")?;
        Ok(publisher)
    }

    pub fn publish(&mut self, values: &[(&str, Option<f64>)]) -> Result<()> {
        validate(values)?;
        let desired: BTreeMap<_, _> = values
            .iter()
            .map(|(name, value)| (*name, encode(*value)))
            .collect();
        for (&name, &value) in &desired {
            if self.instances.contains_key(name) {
                continue;
            }
            let id = self.next_id;
            self.next_id = id.checked_add(1).context("RTSS instance IDs exhausted")?;
            let wname = wide(name);
            // SAFETY: Provider is live, name is terminated and GUID is valid.
            let raw = unsafe {
                PerfCreateInstance(self.handle.as_ptr(), &COUNTERSET, wname.as_ptr(), id)
            };
            let instance = NonNull::new(raw)
                .ok_or_else(std::io::Error::last_os_error)
                .with_context(|| format!("create RTSS metric {name}"))?;
            // Insert before writing so errors cannot leak the instance.
            self.instances.insert(name.to_owned(), (instance, 0));
            if value != 0 {
                // SAFETY: Instance belongs to this provider and counter 1 is an unsigned 64-bit value.
                status(unsafe {
                    PerfSetULongLongCounterValue(self.handle.as_ptr(), raw, 1, value)
                })
                .with_context(|| format!("initialize RTSS metric {name}"))?;
                self.instances.get_mut(name).expect("just inserted").1 = value;
            }
        }
        for (name, (instance, previous)) in &mut self.instances {
            let value = desired
                .get(name.as_str())
                .copied()
                .unwrap_or(UNAVAILABLE_RAW);
            if value == *previous {
                continue;
            }
            // SAFETY: Instance remains registered with this provider and counter type is u64.
            status(unsafe {
                PerfSetULongLongCounterValue(self.handle.as_ptr(), instance.as_ptr(), 1, value)
            })
            .with_context(|| format!("update RTSS metric {name}"))?;
            *previous = value;
        }
        Ok(())
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        for (instance, _) in self.instances.values() {
            // SAFETY: Each instance is owned by this live provider and deleted exactly once.
            let _ = unsafe { PerfDeleteInstance(self.handle.as_ptr(), instance.as_ptr()) };
        }
        // SAFETY: The live provider handle is uniquely owned by self.
        let _ = unsafe { PerfStopProvider(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn rtss_schema_layout() {
        assert_eq!(std::mem::size_of::<Template>(), 72);
        assert_eq!(std::mem::offset_of!(Template, counter), 40);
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
        assert!(validate(&[("PMU_IPC", None), ("Host_CPU", Some(0.0))]).is_ok());
        assert!(validate(&[("foo", None), ("FOO", None)]).is_err());
        assert!(validate(&[("bad(name)", None)]).is_err());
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
    #[ignore = "requires installed zen2top Windows counter registration"]
    fn rtss_live_pdh_persistent_catalog() {
        let mut p = Publisher::new().unwrap();
        assert!(Publisher::new().is_err());
        p.publish(&[
            ("test_metric", Some(2.84)),
            ("test_zero", Some(0.0)),
            ("test_late", None),
        ])
        .unwrap();
        let mut raw = ptr::null_mut();
        // SAFETY: Valid writable output; null data source selects live counters.
        assert_eq!(unsafe { PdhOpenQueryW(ptr::null(), 0, &mut raw) }, 0);
        let q = Query(raw);
        let counters: Vec<_> = ["test_metric", "test_zero", "test_late"]
            .iter()
            .map(|name| {
                let path = wide(&format!("\\zen2top({name})\\Value"));
                let mut c = ptr::null_mut();
                // SAFETY: Query is live, path terminated and output writable.
                assert_eq!(
                    unsafe { PdhAddEnglishCounterW(q.0, path.as_ptr(), 0, &mut c) },
                    0
                );
                c
            })
            .collect();
        let read = || -> Option<Vec<u64>> {
            // SAFETY: The query is live for this call.
            if unsafe { PdhCollectQueryData(q.0) } != 0 {
                return None;
            }
            counters
                .iter()
                .map(|&c| {
                    let mut out = FormattedCounterValue {
                        status: 0,
                        double_value: 0.0,
                    };
                    // SAFETY: Counter is owned by live query and output matches PDH_FMT_DOUBLE.
                    let code =
                        unsafe { PdhGetFormattedCounterValue(c, 0x200, ptr::null_mut(), &mut out) };
                    (code == 0 && out.status <= 1).then_some(out.double_value as u64)
                })
                .collect()
        };
        let expect = |expected: &[u64]| {
            let start = Instant::now();
            loop {
                let actual = read();
                if actual.as_deref() == Some(expected) {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "PDH: {actual:?}, expected {expected:?}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        expect(&[2840, 0, UNAVAILABLE_RAW]);
        p.publish(&[
            ("test_metric", None),
            ("test_zero", Some(0.0)),
            ("test_late", Some(1234.567)),
        ])
        .unwrap();
        expect(&[UNAVAILABLE_RAW, 0, 1234567]);
        p.publish(&[]).unwrap();
        expect(&[UNAVAILABLE_RAW; 3]);
    }
}
