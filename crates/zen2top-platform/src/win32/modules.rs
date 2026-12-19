//! Loaded PE modules and explicit, per-image IFEO large-page settings.
//!
//! The native loader opens `LargePageDLLs` as a subkey of the executable's
//! IFEO key and queries DWORD values named by DLL basename. These settings
//! affect future image loads; they do not prove current large-page backing.
//! Verified against Windows 11 ntdll 10.0.26100.9974: RVA 0x11de5a
//! opens the subkey, RVA 0x14587 queries a four-byte DWORD by DLL basename,
//! and RVA 0x1458c checks for a nonzero value.

use super::handle::SafeHandle;
use std::{
    ffi::{c_void, OsString},
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, RawHandle},
    },
    path::PathBuf,
    ptr,
};

const TH32CS_SNAPMODULE: u32 = 0x0000_0008;
const TH32CS_SNAPMODULE32: u32 = 0x0000_0010;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_BAD_LENGTH: i32 = 24;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_MORE_DATA: i32 = 234;
const ERROR_NO_MORE_ITEMS: i32 = 259;
const ERROR_PARTIAL_COPY: i32 = 299;
const ERROR_CANCELLED: i32 = 1223;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_VM_READ: u32 = 0x0010;
const LIST_MODULES_ALL: u32 = 0x03;
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const KEY_WOW64_64KEY: u32 = 0x0100;
const REG_DWORD: u32 = 4;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ELEVATION: i32 = 20;
const HKLM: RawHandle = -2147483646isize as RawHandle;
const IFEO_ROOT: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

#[repr(C)]
struct ModuleEntry {
    size: u32,
    module_id: u32,
    pid: u32,
    global_usage: u32,
    process_usage: u32,
    base_address: *mut u8,
    base_size: u32,
    module: RawHandle,
    name: [u16; 256],
    path: [u16; 260],
}

impl ModuleEntry {
    fn new() -> Self {
        Self {
            size: size_of::<Self>() as u32,
            module_id: 0,
            pid: 0,
            global_usage: 0,
            process_usage: 0,
            base_address: ptr::null_mut(),
            base_size: 0,
            module: ptr::null_mut(),
            name: [0; 256],
            path: [0; 260],
        }
    }
}

#[repr(C)]
struct ModuleInfo {
    base_of_dll: *mut c_void,
    size_of_image: u32,
    entry_point: *mut c_void,
}

impl Default for ModuleInfo {
    fn default() -> Self {
        Self {
            base_of_dll: ptr::null_mut(),
            size_of_image: 0,
            entry_point: ptr::null_mut(),
        }
    }
}

// SAFETY: These signatures match the kernel32 ABI, MODULEENTRY32W, and MODULEINFO layouts.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> RawHandle;
    fn Module32FirstW(snapshot: RawHandle, entry: *mut ModuleEntry) -> i32;
    fn Module32NextW(snapshot: RawHandle, entry: *mut ModuleEntry) -> i32;
    fn GetCurrentProcess() -> RawHandle;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
    fn K32EnumProcessModulesEx(
        process: RawHandle,
        modules: *mut RawHandle,
        cb: u32,
        needed: *mut u32,
        filter_flag: u32,
    ) -> i32;
    fn K32GetModuleInformation(
        process: RawHandle,
        module: RawHandle,
        modinfo: *mut ModuleInfo,
        cb: u32,
    ) -> i32;
    fn K32GetModuleFileNameExW(
        process: RawHandle,
        module: RawHandle,
        filename: *mut u16,
        size: u32,
    ) -> u32;
}

// SAFETY: These declarations match the advapi32 registry and token APIs.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: RawHandle, access: u32, token: *mut RawHandle) -> i32;
    fn GetTokenInformation(
        token: RawHandle,
        class: i32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn RegOpenKeyExW(
        key: RawHandle,
        subkey: *const u16,
        options: u32,
        access: u32,
        result: *mut RawHandle,
    ) -> i32;
    fn RegCreateKeyExW(
        key: RawHandle,
        subkey: *const u16,
        reserved: u32,
        class: *mut u16,
        options: u32,
        access: u32,
        security: *const c_void,
        result: *mut RawHandle,
        disposition: *mut u32,
    ) -> i32;
    fn RegCloseKey(key: RawHandle) -> i32;
    fn RegQueryValueExW(
        key: RawHandle,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        size: *mut u32,
    ) -> i32;
    fn RegEnumValueW(
        key: RawHandle,
        index: u32,
        name: *mut u16,
        name_size: *mut u32,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        data_size: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        key: RawHandle,
        name: *const u16,
        reserved: u32,
        kind: u32,
        data: *const u8,
        size: u32,
    ) -> i32;
}

/// One mapped PE image, including the main executable when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModule {
    pub name: OsString,
    pub base_address: usize,
    pub size_bytes: u32,
    pub path: PathBuf,
    /// The fixed Toolhelp path buffer is saturated; the path may be incomplete.
    pub path_may_be_truncated: bool,
}

impl LoadedModule {
    /// Returns the UTF-8 lossy module basename (falling back to the path file name).
    pub fn image_name(&self) -> String {
        if !self.name.is_empty() {
            return self.name.to_string_lossy().into_owned();
        }
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Outcome of a graceful live process module enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleEnumerationStatus {
    Enumerated,
    AccessDenied,
    ProcessNotFound,
    Unavailable(String),
}

/// Result of enumerating loaded PE modules for a target PID without panicking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessModulesSnapshot {
    pub pid: u32,
    pub status: ModuleEnumerationStatus,
    pub modules: Vec<LoadedModule>,
}

fn wide_field(field: &[u16]) -> OsString {
    let end = field
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(field.len());
    OsString::from_wide(&field[..end])
}

fn module_snapshot(pid: u32) -> io::Result<SafeHandle> {
    // A zero PID would silently select the current process.
    if pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target PID is zero",
        ));
    }
    // A changing loader list can produce ERROR_BAD_LENGTH; bound the retries.
    for _ in 0..4 {
        // SAFETY: The flags request read-only native and WOW64 module snapshots.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
        if raw as isize != -1 {
            // SAFETY: A successful snapshot returns a uniquely owned CloseHandle-compatible handle.
            return unsafe { SafeHandle::from_raw_owned(raw) }
                .ok_or_else(|| io::Error::other("invalid module snapshot handle"));
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error(),
            Some(ERROR_BAD_LENGTH | ERROR_PARTIAL_COPY)
        ) {
            return Err(error);
        }
    }
    Err(io::Error::from_raw_os_error(ERROR_BAD_LENGTH))
}

fn query_full_module_path(process: RawHandle, module: RawHandle) -> Option<PathBuf> {
    let mut cap = 1024usize;
    while cap <= 32_768 {
        let mut buf = vec![0u16; cap];
        // SAFETY: `process` is a valid read-capable process handle, `module` is a module
        // handle/base address in that process, and `buf` is writable for `cap` UTF-16 units.
        let len = unsafe { K32GetModuleFileNameExW(process, module, buf.as_mut_ptr(), cap as u32) }
            as usize;
        if len == 0 {
            return None;
        }
        if len < cap {
            return Some(PathBuf::from(OsString::from_wide(&buf[..len])));
        }
        cap = cap.saturating_mul(2);
    }
    None
}

/// Enumerates loaded PE modules using an already-opened read-capable process handle
/// (`PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`), avoiding PID recycling races and
/// `MAX_PATH` Toolhelp path truncation.
pub fn enumerate_modules_from_handle(process: &SafeHandle) -> io::Result<Vec<LoadedModule>> {
    let mut handles: Vec<RawHandle> = vec![ptr::null_mut(); 128];
    let mut count = 0usize;
    let mut succeeded = false;
    for _ in 0..4 {
        let cb =
            u32::try_from(handles.len().saturating_mul(size_of::<RawHandle>())).unwrap_or(u32::MAX);
        let mut needed = 0u32;
        // SAFETY: `process` is a live owned handle, `handles` has `cb` writable bytes,
        // and `needed` is a writable output DWORD.
        let ok = unsafe {
            K32EnumProcessModulesEx(
                process.as_raw_handle(),
                handles.as_mut_ptr(),
                cb,
                &mut needed,
                LIST_MODULES_ALL,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let needed_count = (needed as usize) / size_of::<RawHandle>();
        if needed_count <= handles.len() {
            count = needed_count;
            succeeded = true;
            break;
        }
        handles.resize(needed_count.saturating_add(32), ptr::null_mut());
    }
    if !succeeded {
        return Err(io::Error::from_raw_os_error(ERROR_MORE_DATA));
    }

    let mut modules = Vec::with_capacity(count);
    for &module in &handles[..count] {
        if module.is_null() {
            continue;
        }
        let mut info = ModuleInfo::default();
        // SAFETY: `process` is live, `module` came from K32EnumProcessModulesEx, and `info`
        // matches the ABI size of `MODULEINFO`.
        let ok = unsafe {
            K32GetModuleInformation(
                process.as_raw_handle(),
                module,
                &mut info,
                size_of::<ModuleInfo>() as u32,
            )
        };
        if ok == 0 || info.base_of_dll.is_null() || info.size_of_image == 0 {
            continue;
        }
        let Some(path) = query_full_module_path(process.as_raw_handle(), module) else {
            continue;
        };
        let name = path
            .file_name()
            .map(OsString::from)
            .unwrap_or_else(|| path.as_os_str().to_os_string());
        modules.push(LoadedModule {
            name,
            base_address: info.base_of_dll as usize,
            size_bytes: info.size_of_image,
            path,
            path_may_be_truncated: false,
        });
    }
    Ok(modules)
}

/// Enumerates loaded PE modules for `pid`, expanding truncated Toolhelp paths when
/// read-only process access is available, and degrading gracefully on
/// `ERROR_ACCESS_DENIED` or missing/exited processes without panicking.
pub fn enumerate_process_modules_graceful(pid: u32) -> ProcessModulesSnapshot {
    match enumerate_modules(pid) {
        Ok(mut modules) => {
            if modules.iter().any(|m| m.path_may_be_truncated) {
                let rights = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
                // SAFETY: Request read-only query/VM-read access solely to expand truncated paths.
                let raw = unsafe { OpenProcess(rights, 0, pid) };
                // SAFETY: OpenProcess returns an owned CloseHandle-compatible handle or null.
                if let Some(handle) = unsafe { SafeHandle::from_raw_owned(raw) } {
                    for module in &mut modules {
                        if module.path_may_be_truncated && module.base_address != 0 {
                            if let Some(full) = query_full_module_path(
                                handle.as_raw_handle(),
                                module.base_address as RawHandle,
                            ) {
                                module.path = full;
                                module.path_may_be_truncated = false;
                            }
                        }
                    }
                }
            }
            ProcessModulesSnapshot {
                pid,
                status: ModuleEnumerationStatus::Enumerated,
                modules,
            }
        }
        Err(error) => {
            let status = match error.raw_os_error() {
                Some(ERROR_ACCESS_DENIED) => ModuleEnumerationStatus::AccessDenied,
                Some(ERROR_INVALID_PARAMETER) => ModuleEnumerationStatus::ProcessNotFound,
                _ if error.kind() == io::ErrorKind::InvalidInput => {
                    ModuleEnumerationStatus::ProcessNotFound
                }
                _ => ModuleEnumerationStatus::Unavailable(error.to_string()),
            };
            ProcessModulesSnapshot {
                pid,
                status,
                modules: Vec::new(),
            }
        }
    }
}

/// Enumerates loaded modules by PID without opening a write-capable process
/// handle. Paths are limited to the native MODULEENTRY32W path capacity.
/// Snapshot failures (including access denied) propagate as OS errors.
pub fn enumerate_modules(pid: u32) -> io::Result<Vec<LoadedModule>> {
    let snapshot = module_snapshot(pid)?;
    let mut entry = ModuleEntry::new();
    let mut modules = Vec::new();
    // SAFETY: The snapshot remains live and entry is initialized with its ABI size.
    let mut found = unsafe { Module32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        modules.push(LoadedModule {
            name: wide_field(&entry.name),
            base_address: entry.base_address as usize,
            size_bytes: entry.base_size,
            path: PathBuf::from(wide_field(&entry.path)),
            path_may_be_truncated: !entry.path[..entry.path.len() - 1].contains(&0),
        });
        entry.size = size_of::<ModuleEntry>() as u32;
        // SAFETY: The same live snapshot and writable entry are valid.
        found = unsafe { Module32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES) {
        return Err(error);
    }
    Ok(modules)
}

/// Queries actual elevation of the current primary process token. This does
/// not enable privileges, request UAC elevation, or assume administrator
/// group membership implies elevation.
pub fn is_elevated() -> io::Result<bool> {
    let mut raw = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a borrowed pseudo-handle; raw is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful OpenProcessToken returns an owned CloseHandle-compatible handle.
    let token = unsafe { SafeHandle::from_raw_owned(raw) }
        .ok_or_else(|| io::Error::other("invalid process token handle"))?;
    let mut elevated = 0u32;
    let mut returned = 0;
    // SAFETY: TOKEN_ELEVATION is a single DWORD, and both output buffers are writable.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TOKEN_ELEVATION,
            (&mut elevated as *mut u32).cast(),
            size_of::<u32>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if returned != size_of::<u32>() as u32 {
        return Err(invalid_data("invalid TOKEN_ELEVATION size"));
    }
    Ok(elevated != 0)
}

/// Registry handles require RegCloseKey rather than CloseHandle.
struct RegistryKey(RawHandle);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: This owns a successfully opened/created HKEY, never the HKLM pseudo-handle.
        unsafe { RegCloseKey(self.0) };
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn validate_basename(name: &str) -> io::Result<()> {
    // Only a single image basename is accepted, never an arbitrary registry
    // subkey, full path, or empty/default registry value name.
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an image basename",
        ));
    }
    Ok(())
}

fn ifeo_path(exe_name: &str) -> io::Result<String> {
    validate_basename(exe_name)?;
    Ok(format!(r"{IFEO_ROOT}\{exe_name}"))
}

fn dll_path(exe_name: &str) -> io::Result<String> {
    Ok(format!(r"{}\LargePageDLLs", ifeo_path(exe_name)?))
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn parse_dword(kind: u32, data: &[u8]) -> io::Result<bool> {
    if kind != REG_DWORD {
        return Err(invalid_data("IFEO setting is not REG_DWORD"));
    }
    let bytes = data
        .try_into()
        .map_err(|_| invalid_data("invalid IFEO DWORD size"))?;
    Ok(u32::from_le_bytes(bytes) != 0)
}

fn format_dword(enabled: bool) -> [u8; 4] {
    u32::from(enabled).to_le_bytes()
}

impl RegistryKey {
    fn open(path: &str) -> io::Result<Option<Self>> {
        let path = wide(path);
        let mut raw = ptr::null_mut();
        // SAFETY: The predefined HKLM handle, NUL-terminated path and output pointer
        // are valid; access is query-only, with an explicit native registry view.
        let status = unsafe {
            RegOpenKeyExW(
                HKLM,
                path.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
                &mut raw,
            )
        };
        match status {
            0 => Ok(Some(Self(raw))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            error => Err(io::Error::from_raw_os_error(error)),
        }
    }

    fn create_for_write(path: &str) -> io::Result<Self> {
        let path = wide(path);
        let mut raw = ptr::null_mut();
        // SAFETY: The path is validated, the output pointer is writable, and null
        // class/security/disposition select defaults. Only value-setting access is requested.
        let status = unsafe {
            RegCreateKeyExW(
                HKLM,
                path.as_ptr(),
                0,
                ptr::null_mut(),
                0,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                ptr::null(),
                &mut raw,
                ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        Ok(Self(raw))
    }

    fn read_flag(&self, name: &str) -> io::Result<Option<bool>> {
        let name = wide(name);
        self.read_wide_flag(&name)
    }

    fn read_wide_flag(&self, name: &[u16]) -> io::Result<Option<bool>> {
        let mut kind = 0;
        let mut data = [0; 4];
        let mut size = data.len() as u32;
        // SAFETY: The key is live; name is NUL-terminated; outputs match their capacities.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                ptr::null_mut(),
                &mut kind,
                data.as_mut_ptr(),
                &mut size,
            )
        };
        match status {
            0 => Ok(Some(parse_dword(
                kind,
                data.get(..size as usize)
                    .ok_or_else(|| invalid_data("invalid IFEO DWORD size"))?,
            )?)),
            ERROR_FILE_NOT_FOUND => Ok(None),
            ERROR_MORE_DATA => Err(invalid_data("oversized IFEO DWORD")),
            error => Err(io::Error::from_raw_os_error(error)),
        }
    }

    fn read_dll_flags(&self) -> io::Result<Vec<DllLargePageSetting>> {
        // Registry value names are limited to 16,383 UTF-16 code units.
        let mut name = vec![0u16; 16_384];
        let mut settings = Vec::new();
        for index in 0..u32::MAX {
            let mut name_size = name.len() as u32;
            // SAFETY: The live key and writable name buffer have the advertised
            // capacity. Null data/type outputs request only the value name.
            let status = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut name_size,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            match status {
                ERROR_NO_MORE_ITEMS => return Ok(settings),
                0 => {
                    let units = name
                        .get_mut(..=name_size as usize)
                        .ok_or_else(|| invalid_data("invalid IFEO value name length"))?;
                    // An unnamed default value is not a DLL basename.
                    if name_size == 0 {
                        continue;
                    }
                    units[name_size as usize] = 0;
                    if let Some(enabled) = self.read_wide_flag(units)? {
                        settings.push(DllLargePageSetting {
                            name: OsString::from_wide(&units[..name_size as usize]),
                            enabled,
                        });
                    }
                }
                ERROR_MORE_DATA => return Err(invalid_data("oversized IFEO value")),
                error => return Err(io::Error::from_raw_os_error(error)),
            }
        }
        Err(invalid_data("too many IFEO values"))
    }

    fn write_flag(&self, name: &str, enabled: bool) -> io::Result<()> {
        let name = wide(name);
        let data = format_dword(enabled);
        // SAFETY: The owned HKEY is live, name is NUL-terminated, and the DWORD
        // buffer contains exactly the number of bytes passed to the API.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                REG_DWORD,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DllLargePageSetting {
    pub name: OsString,
    pub enabled: bool,
}

/// Missing master and DLL values are distinct from explicitly disabled ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IfeoSettings {
    pub use_large_pages: Option<bool>,
    pub large_page_dlls: Vec<DllLargePageSetting>,
}

/// Reads the base image-name HKLM IFEO key in the native 64-bit registry
/// view. Path-filtered IFEO overrides are not resolved. Missing keys and
/// values are normal; denied or malformed data is returned as an error.
pub fn read_ifeo(exe_name: &str) -> io::Result<IfeoSettings> {
    let master_path = ifeo_path(exe_name)?;
    let dll_path = dll_path(exe_name)?;
    let use_large_pages = match RegistryKey::open(&master_path)? {
        Some(key) => key.read_flag("UseLargePages")?,
        None => None,
    };
    let large_page_dlls = match RegistryKey::open(&dll_path)? {
        Some(key) => key.read_dll_flags()?,
        None => Vec::new(),
    };
    Ok(IfeoSettings {
        use_large_pages,
        large_page_dlls,
    })
}

/// The interactive caller must explicitly confirm the intended change after
/// displaying its target and warnings. Default/cancel never authorizes a write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IfeoConfirmation {
    #[default]
    Denied,
    Confirmed,
}

fn confirmed_write(
    confirmation: IfeoConfirmation,
    elevation: impl FnOnce() -> io::Result<bool>,
    write: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if confirmation != IfeoConfirmation::Confirmed {
        return Err(io::Error::from_raw_os_error(ERROR_CANCELLED));
    }
    if !elevation()? {
        return Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED));
    }
    write()
}

enum IfeoFlag<'a> {
    Master,
    Dll(&'a str),
}

fn update_flag(
    exe_name: &str,
    flag: IfeoFlag<'_>,
    enabled: bool,
    confirmation: IfeoConfirmation,
    elevation: impl FnOnce() -> io::Result<bool>,
    write: impl FnOnce(&str, &str, bool) -> io::Result<()>,
) -> io::Result<()> {
    let (path, name) = match flag {
        IfeoFlag::Master => (ifeo_path(exe_name)?, "UseLargePages"),
        IfeoFlag::Dll(name) => {
            validate_basename(name)?;
            (dll_path(exe_name)?, name)
        }
    };
    confirmed_write(confirmation, elevation, || write(&path, name, enabled))
}

fn write_registry_flag(path: &str, name: &str, enabled: bool) -> io::Result<()> {
    RegistryKey::create_for_write(path)?.write_flag(name, enabled)
}

/// Sets only the per-image master DWORD, after explicit confirmation and a
/// fresh elevation check. The caller must explain restart and target risks.
pub fn set_use_large_pages(
    exe_name: &str,
    enabled: bool,
    confirmation: IfeoConfirmation,
) -> io::Result<()> {
    update_flag(
        exe_name,
        IfeoFlag::Master,
        enabled,
        confirmation,
        is_elevated,
        write_registry_flag,
    )
}

/// Sets only the named DLL DWORD; other DLL entries and the master are left
/// untouched. The caller must show any protected-module warnings before
/// confirming. This does not enable the master setting automatically.
pub fn set_large_page_dll(
    exe_name: &str,
    dll_name: &str,
    enabled: bool,
    confirmation: IfeoConfirmation,
) -> io::Result<()> {
    update_flag(
        exe_name,
        IfeoFlag::Dll(dll_name),
        enabled,
        confirmation,
        is_elevated,
        write_registry_flag,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn individual_updates_target_only_the_confirmed_value() {
        use std::collections::BTreeMap;
        let exe = "game.exe";
        let master = ifeo_path(exe).unwrap();
        let dlls = dll_path(exe).unwrap();
        let mut registry = BTreeMap::from([
            ((master.clone(), "Debugger".to_owned()), vec![42]),
            ((master.clone(), "UseLargePages".to_owned()), vec![0; 4]),
            ((dlls.clone(), "other.dll".to_owned()), vec![1, 0, 0, 0]),
        ]);
        let before = registry.clone();
        let denied = update_flag(
            exe,
            IfeoFlag::Dll("new.dll"),
            true,
            IfeoConfirmation::Confirmed,
            || Ok(false),
            |_, _, _| panic!("opened registry"),
        );
        assert_eq!(
            denied.unwrap_err().raw_os_error(),
            Some(ERROR_ACCESS_DENIED)
        );
        assert_eq!(registry, before);
        for flag in [IfeoFlag::Master, IfeoFlag::Dll("new.dll")] {
            update_flag(
                exe,
                flag,
                true,
                IfeoConfirmation::Confirmed,
                || Ok(true),
                |path, name, enabled| {
                    registry.insert(
                        (path.to_owned(), name.to_owned()),
                        format_dword(enabled).to_vec(),
                    );
                    Ok(())
                },
            )
            .unwrap();
        }
        assert_eq!(
            registry,
            BTreeMap::from([
                ((master.clone(), "Debugger".to_owned()), vec![42]),
                ((master, "UseLargePages".to_owned()), vec![1, 0, 0, 0]),
                ((dlls.clone(), "other.dll".to_owned()), vec![1, 0, 0, 0]),
                ((dlls, "new.dll".to_owned()), vec![1, 0, 0, 0]),
            ])
        );
    }

    #[test]
    fn native_module_snapshot_contains_current_exe_and_ntdll() {
        let modules = enumerate_modules(std::process::id()).unwrap();
        let executable = std::env::current_exe().unwrap();
        assert!(modules
            .iter()
            .any(|module| module.name == executable.file_name().unwrap()));
        assert!(modules.iter().any(|module| module
            .name
            .to_string_lossy()
            .eq_ignore_ascii_case("ntdll.dll")));
        assert!(modules.iter().all(|module| module.base_address != 0
            && module.size_bytes > 0
            && module.path.is_absolute()));
        assert_eq!(
            enumerate_modules(0).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn dword_parsing_and_formatting_preserve_flag_semantics() {
        for enabled in [false, true] {
            let bytes = format_dword(enabled);
            assert_eq!(bytes, [u8::from(enabled), 0, 0, 0]);
            assert_eq!(parse_dword(REG_DWORD, &bytes).unwrap(), enabled);
        }
        assert!(parse_dword(REG_DWORD, &u32::MAX.to_le_bytes()).unwrap());
        for (kind, bytes) in [
            (1, &[1, 0, 0, 0][..]),
            (REG_DWORD, &[1, 0][..]),
            (REG_DWORD, &[0; 8][..]),
        ] {
            assert_eq!(
                parse_dword(kind, bytes).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn only_image_basenames_can_address_ifeo() {
        assert_eq!(
            ifeo_path("My Game.exe").unwrap(),
            format!(r"{IFEO_ROOT}\My Game.exe")
        );
        assert_eq!(
            dll_path("My Game.exe").unwrap(),
            format!(r"{IFEO_ROOT}\My Game.exe\LargePageDLLs")
        );
        for invalid in [
            "",
            ".",
            "..",
            "a\\b.exe",
            "C:\\b.exe",
            "a/b.exe",
            "x\0.exe",
            "x.exe ",
            "x.exe.",
        ] {
            assert_eq!(
                ifeo_path(invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn confirmation_and_elevation_gate_precede_every_write() {
        let refused = confirmed_write(
            IfeoConfirmation::default(),
            || panic!("elevation queried"),
            || panic!("write attempted"),
        );
        assert_eq!(refused.unwrap_err().raw_os_error(), Some(ERROR_CANCELLED));
        let denied = confirmed_write(
            IfeoConfirmation::Confirmed,
            || Ok(false),
            || panic!("write attempted"),
        );
        assert_eq!(
            denied.unwrap_err().raw_os_error(),
            Some(ERROR_ACCESS_DENIED)
        );
        let query_failure = confirmed_write(
            IfeoConfirmation::Confirmed,
            || Err(io::Error::from_raw_os_error(6)),
            || panic!("write attempted"),
        );
        assert_eq!(query_failure.unwrap_err().raw_os_error(), Some(6));
        let denied_by_registry = confirmed_write(
            IfeoConfirmation::Confirmed,
            || Ok(true),
            || Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED)),
        );
        assert_eq!(
            denied_by_registry.unwrap_err().raw_os_error(),
            Some(ERROR_ACCESS_DENIED)
        );
        assert!(confirmed_write(IfeoConfirmation::Confirmed, || Ok(true), || Ok(())).is_ok());
    }

    #[test]
    fn native_token_and_cancelled_public_setters_never_write_hklm() {
        let _ = is_elevated().unwrap();
        assert_eq!(
            set_use_large_pages("zen2top-ifeo-test.exe", true, IfeoConfirmation::Denied)
                .unwrap_err()
                .raw_os_error(),
            Some(ERROR_CANCELLED)
        );
        assert_eq!(
            set_large_page_dll(
                "zen2top-ifeo-test.exe",
                "test.dll",
                true,
                IfeoConfirmation::Denied
            )
            .unwrap_err()
            .raw_os_error(),
            Some(ERROR_CANCELLED)
        );
    }

    #[test]
    fn native_read_of_missing_image_key_is_empty() {
        let name = format!(
            "zen2top-ifeo-test-{}-{}.exe",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        assert_eq!(read_ifeo(&name).unwrap(), IfeoSettings::default());
    }
}
