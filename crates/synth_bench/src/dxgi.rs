//! Self-contained, non-focus-stealing Win32 + D3D11 + DXGI render harness (`AG-02`).
//!
//! Creates a tool window with `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` and shows it
//! exclusively with `SW_SHOWNOACTIVATE` so user keyboard/mouse focus is never stolen.

use std::{ffi::c_void, io, mem::size_of, ptr, time::Instant};

/// Mode for `synth-dxgi-gpu`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxgiMode {
    /// Saturates GPU 3D (>=97%) via a heavy fullscreen-triangle pixel shader with minimal CPU submission.
    GpuHeavy,
    /// Small windowed flip-model swapchain composed by DWM (`Composed: Flip`).
    WindowedComposed,
}

#[cfg(windows)]
mod imp {
    use super::*;

    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WS_OVERLAPPED: u32 = 0x0000_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_POPUP: u32 = 0x8000_0000;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const PM_REMOVE: u32 = 0x0001;
    const WM_QUIT: u32 = 0x0012;

    const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
    const D3D11_SDK_VERSION: u32 = 7;
    const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
    const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 0x0000_0020;
    const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
    const D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // IID_ID3D11Texture2D = {6F15AAF2-D208-4E89-9AB4-489535D34F9C}
    const IID_ID3D11_TEXTURE2D: Guid = Guid {
        data1: 0x6F15_AAF2,
        data2: 0xD208,
        data3: 0x4E89,
        data4: [0x9A, 0xB4, 0x48, 0x95, 0x35, 0xD3, 0x4F, 0x9C],
    };

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
        cls_extra: i32,
        wnd_extra: i32,
        instance: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu_name: *const u16,
        class_name: *const u16,
        icon_sm: *mut c_void,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    struct DxgiRational {
        numerator: u32,
        denominator: u32,
    }

    #[repr(C)]
    struct DxgiModeDesc {
        width: u32,
        height: u32,
        refresh_rate: DxgiRational,
        format: u32,
        scanline_ordering: u32,
        scaling: u32,
    }

    #[repr(C)]
    struct DxgiSampleDesc {
        count: u32,
        quality: u32,
    }

    #[repr(C)]
    struct DxgiSwapChainDesc {
        buffer_desc: DxgiModeDesc,
        sample_desc: DxgiSampleDesc,
        buffer_usage: u32,
        buffer_count: u32,
        output_window: *mut c_void,
        windowed: i32,
        swap_effect: u32,
        flags: u32,
    }

    #[repr(C)]
    struct D3d11Viewport {
        top_left_x: f32,
        top_left_y: f32,
        width: f32,
        height: f32,
        min_depth: f32,
        max_depth: f32,
    }

    type D3dCompileFn = unsafe extern "system" fn(
        src_data: *const c_void,
        src_data_size: usize,
        source_name: *const u8,
        defines: *const c_void,
        include: *const c_void,
        entry_point: *const u8,
        target: *const u8,
        flags1: u32,
        flags2: u32,
        code: *mut *mut c_void,
        error_msgs: *mut *mut c_void,
    ) -> i32;

    // SAFETY: Declarations match documented Windows x64 kernel32/user32/d3d11 ABIs.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    }

    // SAFETY: Declarations match documented Windows x64 user32 ABI.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(cls: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        fn ShowWindow(hwnd: *mut c_void, cmd_show: i32) -> i32;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn PeekMessageW(
            msg: *mut Msg,
            hwnd: *mut c_void,
            min_filter: u32,
            max_filter: u32,
            remove_msg: u32,
        ) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    // SAFETY: Declaration matches documented Windows x64 d3d11.dll ABI.
    #[link(name = "d3d11")]
    unsafe extern "system" {
        fn D3D11CreateDeviceAndSwapChain(
            adapter: *mut c_void,
            driver_type: u32,
            software: *mut c_void,
            flags: u32,
            feature_levels: *const u32,
            feature_level_count: u32,
            sdk_version: u32,
            swap_chain_desc: *const DxgiSwapChainDesc,
            swap_chain: *mut *mut c_void,
            device: *mut *mut c_void,
            feature_level: *mut u32,
            immediate_context: *mut *mut c_void,
        ) -> i32;
    }

    struct ComPtr(*mut c_void);

    impl ComPtr {
        fn new(ptr: *mut c_void) -> Option<Self> {
            (!ptr.is_null()).then_some(Self(ptr))
        }

        fn as_ptr(&self) -> *mut c_void {
            self.0
        }

        unsafe fn vtable(&self) -> *const *const c_void {
            // SAFETY: COM objects begin with a pointer to their vtable pointer array.
            unsafe { *(self.0 as *const *const *const c_void) }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Every COM interface implements `IUnknown::Release` at vtable slot 2.
                unsafe {
                    let vtbl = self.vtable();
                    let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(*vtbl.add(2));
                    release(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    struct WindowGuard(*mut c_void);

    impl Drop for WindowGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Destroys the window created on this thread exactly once.
                unsafe {
                    DestroyWindow(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    struct ModuleGuard(*mut c_void);

    impl Drop for ModuleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the dynamically loaded DLL handle once.
                unsafe {
                    FreeLibrary(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        // SAFETY: Delegates all messages to Windows' default window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn compile_shader(
        d3d_compile: D3dCompileFn,
        source: &str,
        entry: &str,
        target: &str,
    ) -> io::Result<ComPtr> {
        let mut entry_c = entry.as_bytes().to_vec();
        entry_c.push(0);
        let mut target_c = target.as_bytes().to_vec();
        target_c.push(0);
        let mut code: *mut c_void = ptr::null_mut();
        let mut errs: *mut c_void = ptr::null_mut();
        // SAFETY: All pointers are valid NUL-terminated strings or writable out-pointers.
        let hr = unsafe {
            d3d_compile(
                source.as_ptr().cast(),
                source.len(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                entry_c.as_ptr(),
                target_c.as_ptr(),
                0,
                0,
                &mut code,
                &mut errs,
            )
        };
        let _err_guard = ComPtr::new(errs);
        if hr < 0 {
            return Err(io::Error::other(format!(
                "D3DCompile({entry}, {target}) failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }
        ComPtr::new(code).ok_or_else(|| io::Error::other("D3DCompile returned null bytecode"))
    }

    fn blob_bytes(blob: &ComPtr) -> &[u8] {
        // SAFETY: `ID3DBlob` vtable slots 3 and 4 are `GetBufferPointer` and `GetBufferSize`.
        unsafe {
            let vtbl = blob.vtable();
            let get_ptr: unsafe extern "system" fn(*mut c_void) -> *const c_void =
                std::mem::transmute(*vtbl.add(3));
            let get_size: unsafe extern "system" fn(*mut c_void) -> usize =
                std::mem::transmute(*vtbl.add(4));
            let p = get_ptr(blob.as_ptr()) as *const u8;
            let len = get_size(blob.as_ptr());
            std::slice::from_raw_parts(p, len)
        }
    }

    const VS_SRC: &str = r#"
struct VSOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VSOut main(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id == 2) ? 3.0 : -1.0, (id == 1) ? 3.0 : -1.0);
    o.pos = float4(p, 0.0, 1.0);
    o.uv = p * 0.5 + 0.5;
    return o;
}
"#;

    const PS_HEAVY_SRC: &str = r#"
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float4 acc = float4(uv.x + 0.1, uv.y + 0.2, 0.3, 1.0);
    [loop]
    for (int i = 0; i < 640; ++i) {
        acc.x = sin(acc.x * 1.6180339 + acc.y) * 0.5 + 0.5;
        acc.y = cos(acc.y * 1.4142135 + acc.z) * 0.5 + 0.5;
        acc.z = sin(acc.z * 1.7320508 + acc.x) * 0.5 + 0.5;
        acc.w = frac(acc.x + acc.y + acc.z);
    }
    return float4(acc.xyz, 1.0);
}
"#;

    const PS_LIGHT_SRC: &str = r#"
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    return float4(uv.x, uv.y, 0.25, 1.0);
}
"#;

    pub fn run_dxgi(mode: DxgiMode, duration_sec: Option<u64>) -> io::Result<()> {
        let (width, height, style, sync_interval, ps_src) = match mode {
            DxgiMode::GpuHeavy => (1920u32, 1080u32, WS_POPUP, 0u32, PS_HEAVY_SRC),
            DxgiMode::WindowedComposed => (
                400u32,
                300u32,
                WS_OVERLAPPED | WS_CAPTION,
                1u32,
                PS_LIGHT_SRC,
            ),
        };

        let class_name = utf16("Zen2TopSynthDxgiWindow");
        let title = utf16("zen2top synth_bench dxgi");
        // SAFETY: Null module name returns the current executable's HINSTANCE.
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        let wc = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: 0,
            wnd_proc,
            cls_extra: 0,
            wnd_extra: 0,
            instance: hinst,
            icon: ptr::null_mut(),
            cursor: ptr::null_mut(),
            background: ptr::null_mut(),
            menu_name: ptr::null(),
            class_name: class_name.as_ptr(),
            icon_sm: ptr::null_mut(),
        };
        // SAFETY: `wc` is initialized with valid size, callback, and NUL-terminated class name.
        unsafe {
            RegisterClassExW(&wc);
        }

        // SAFETY: Creates a non-activating tool window (`WS_EX_NOACTIVATE`) that never steals focus.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                title.as_ptr(),
                style,
                40,
                40,
                width as i32,
                height as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _window = WindowGuard(hwnd);

        // SAFETY: `SW_SHOWNOACTIVATE` makes the window visible for DWM/DXGI without stealing focus.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        let sc_desc = DxgiSwapChainDesc {
            buffer_desc: DxgiModeDesc {
                width,
                height,
                refresh_rate: DxgiRational {
                    numerator: 60,
                    denominator: 1,
                },
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                scanline_ordering: 0,
                scaling: 0,
            },
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            buffer_usage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            buffer_count: 2,
            output_window: hwnd,
            windowed: 1,
            swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            flags: 0,
        };

        let mut swap_chain_raw: *mut c_void = ptr::null_mut();
        let mut device_raw: *mut c_void = ptr::null_mut();
        let mut context_raw: *mut c_void = ptr::null_mut();
        let mut feature_level = 0u32;

        // SAFETY: `sc_desc` holds valid window handle; out-pointers are valid writable locals.
        let hr = unsafe {
            D3D11CreateDeviceAndSwapChain(
                ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &sc_desc,
                &mut swap_chain_raw,
                &mut device_raw,
                &mut feature_level,
                &mut context_raw,
            )
        };
        if hr < 0 {
            return Err(io::Error::other(format!(
                "D3D11CreateDeviceAndSwapChain failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }
        let swap_chain =
            ComPtr::new(swap_chain_raw).ok_or_else(|| io::Error::other("null IDXGISwapChain"))?;
        let device =
            ComPtr::new(device_raw).ok_or_else(|| io::Error::other("null ID3D11Device"))?;
        let context =
            ComPtr::new(context_raw).ok_or_else(|| io::Error::other("null ID3D11DeviceContext"))?;

        let mut back_buffer_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `IDXGISwapChain::GetBuffer` is vtable slot 9.
        let hr = unsafe {
            let vtbl = swap_chain.vtable();
            let get_buf: unsafe extern "system" fn(
                *mut c_void,
                u32,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(*vtbl.add(9));
            get_buf(
                swap_chain.as_ptr(),
                0,
                &IID_ID3D11_TEXTURE2D,
                &mut back_buffer_raw,
            )
        };
        if hr < 0 {
            return Err(io::Error::other(format!(
                "IDXGISwapChain::GetBuffer failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }
        let back_buffer =
            ComPtr::new(back_buffer_raw).ok_or_else(|| io::Error::other("null back buffer"))?;

        let mut rtv_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `ID3D11Device::CreateRenderTargetView` is vtable slot 9.
        let hr = unsafe {
            let vtbl = device.vtable();
            let create_rtv: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const c_void,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(*vtbl.add(9));
            create_rtv(
                device.as_ptr(),
                back_buffer.as_ptr(),
                ptr::null(),
                &mut rtv_raw,
            )
        };
        if hr < 0 {
            return Err(io::Error::other(format!(
                "CreateRenderTargetView failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }
        let rtv = ComPtr::new(rtv_raw).ok_or_else(|| io::Error::other("null RTV"))?;

        let dll_name = utf16("d3dcompiler_47.dll");
        // SAFETY: Loads the standard Windows HLSL compiler DLL if present.
        let compiler_mod = unsafe { LoadLibraryW(dll_name.as_ptr()) };
        if compiler_mod.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "d3dcompiler_47.dll unavailable on host",
            ));
        }
        let _compiler_guard = ModuleGuard(compiler_mod);

        // SAFETY: Looks up `D3DCompile` in the loaded `d3dcompiler_47.dll`.
        let compile_addr = unsafe { GetProcAddress(compiler_mod, c"D3DCompile".as_ptr().cast()) };
        if compile_addr.is_null() {
            return Err(io::Error::other("D3DCompile symbol not found"));
        }
        // SAFETY: `D3DCompile` signature matches `D3dCompileFn`.
        let d3d_compile: D3dCompileFn = unsafe { std::mem::transmute(compile_addr) };

        let vs_blob = compile_shader(d3d_compile, VS_SRC, "main", "vs_5_0")?;
        let ps_blob = compile_shader(d3d_compile, ps_src, "main", "ps_5_0")?;
        let vs_bytes = blob_bytes(&vs_blob);
        let ps_bytes = blob_bytes(&ps_blob);

        let mut vs_raw: *mut c_void = ptr::null_mut();
        let mut ps_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `ID3D11Device::CreateVertexShader` (12) and `CreatePixelShader` (15).
        unsafe {
            let vtbl = device.vtable();
            let create_vs: unsafe extern "system" fn(
                *mut c_void,
                *const c_void,
                usize,
                *mut c_void,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(*vtbl.add(12));
            let create_ps: unsafe extern "system" fn(
                *mut c_void,
                *const c_void,
                usize,
                *mut c_void,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(*vtbl.add(15));
            let hr_vs = create_vs(
                device.as_ptr(),
                vs_bytes.as_ptr().cast(),
                vs_bytes.len(),
                ptr::null_mut(),
                &mut vs_raw,
            );
            if hr_vs < 0 {
                return Err(io::Error::other(format!(
                    "CreateVertexShader failed: HRESULT 0x{:08X}",
                    hr_vs as u32
                )));
            }
            let hr_ps = create_ps(
                device.as_ptr(),
                ps_bytes.as_ptr().cast(),
                ps_bytes.len(),
                ptr::null_mut(),
                &mut ps_raw,
            );
            if hr_ps < 0 {
                return Err(io::Error::other(format!(
                    "CreatePixelShader failed: HRESULT 0x{:08X}",
                    hr_ps as u32
                )));
            }
        }
        let vs = ComPtr::new(vs_raw).ok_or_else(|| io::Error::other("null VS"))?;
        let ps = ComPtr::new(ps_raw).ok_or_else(|| io::Error::other("null PS"))?;

        let viewport = D3d11Viewport {
            top_left_x: 0.0,
            top_left_y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let clear_color = [0.08f32, 0.12, 0.18, 1.0];
        let started = Instant::now();
        let draw_passes = match mode {
            DxgiMode::GpuHeavy => 6u32,
            DxgiMode::WindowedComposed => 1u32,
        };

        loop {
            if let Some(secs) = duration_sec {
                if started.elapsed().as_secs() >= secs {
                    break;
                }
            }
            let mut msg = Msg::default();
            // SAFETY: Pumps window messages without blocking so DWM stays responsive.
            while unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                // SAFETY: Standard Win32 message dispatch for our owned window.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            // SAFETY: Invokes documented ID3D11DeviceContext and IDXGISwapChain vtable methods.
            unsafe {
                let cv = context.vtable();
                let ps_set: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const *mut c_void,
                    u32,
                ) = std::mem::transmute(*cv.add(9));
                let vs_set: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const *mut c_void,
                    u32,
                ) = std::mem::transmute(*cv.add(11));
                let draw: unsafe extern "system" fn(*mut c_void, u32, u32) =
                    std::mem::transmute(*cv.add(13));
                let set_topo: unsafe extern "system" fn(*mut c_void, u32) =
                    std::mem::transmute(*cv.add(24));
                let set_rtv: unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    *const *mut c_void,
                    *mut c_void,
                ) = std::mem::transmute(*cv.add(33));
                let set_vp: unsafe extern "system" fn(*mut c_void, u32, *const D3d11Viewport) =
                    std::mem::transmute(*cv.add(44));
                let clear_rtv: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const [f32; 4],
                ) = std::mem::transmute(*cv.add(50));

                let rtv_ptr = rtv.as_ptr();
                set_rtv(context.as_ptr(), 1, &rtv_ptr, ptr::null_mut());
                set_vp(context.as_ptr(), 1, &viewport);
                clear_rtv(context.as_ptr(), rtv_ptr, &clear_color);
                set_topo(context.as_ptr(), D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                vs_set(context.as_ptr(), vs.as_ptr(), ptr::null(), 0);
                ps_set(context.as_ptr(), ps.as_ptr(), ptr::null(), 0);
                for _ in 0..draw_passes {
                    draw(context.as_ptr(), 3, 0);
                }

                let sv = swap_chain.vtable();
                let present: unsafe extern "system" fn(*mut c_void, u32, u32) -> i32 =
                    std::mem::transmute(*sv.add(8));
                let _ = present(swap_chain.as_ptr(), sync_interval, 0);
            }
        }
        Ok(())
    }
}

/// Runs the self-contained synthetic DXGI render harness.
pub fn run_dxgi(mode: DxgiMode, duration_sec: Option<u64>) -> io::Result<()> {
    #[cfg(windows)]
    {
        imp::run_dxgi(mode, duration_sec)
    }
    #[cfg(not(windows))]
    {
        let _ = (mode, duration_sec);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "DXGI harness requires Windows",
        ))
    }
}
