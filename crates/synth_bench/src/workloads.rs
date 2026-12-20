//! Synthetic CPU, memory, microarchitecture, TLB, Win32, and DXGI workloads
//! for `TESTING.md` Hardware-in-the-Loop verification.

use std::{
    hint::black_box,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    dxgi::{run_dxgi, DxgiMode},
    win32::{
        discover_topology, enable_ecoqos_and_idle_priority, pin_current_thread, AlignedBuffer,
        ChildGuard, ExecBuffer, UnbufferedTempFile, WinEvent,
    },
};

/// Canonical synthetic benchmark subcommands matching `TESTING.md` §3.1–3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkKind {
    PointerChase,
    SeqStream,
    BwSaturation,
    BranchMispredict,
    CacheTierL2,
    CacheTierL3,
    MisalignedSplits,
    Stlf4kAlias,
    FalseSharingCcx,
    FalseSharingLocal,
    DepChain,
    DtlbThrash,
    ItlbIcacheJit,
    OpcacheThrash,
    AtomicLockStorm,
    SmtContention,
    SmtSaturated,
    CtxswStorm,
    EcoqosThrottled,
    NoisyNeighbor,
    DiskIoStall,
    SynthDxgiGpuHeavy,
    SynthDxgiWindowedComposed,
    HealthyCompute,
    HelperBurn(usize),
}

impl BenchmarkKind {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let Some(cmd) = args.first().map(String::as_str) else {
            return Err("missing subcommand".into());
        };
        match cmd {
            "pointer-chase" => Ok(Self::PointerChase),
            "seq-stream" => Ok(Self::SeqStream),
            "bw-saturation" => Ok(Self::BwSaturation),
            "branch-mispredict" => Ok(Self::BranchMispredict),
            "cache-tier-l2" => Ok(Self::CacheTierL2),
            "cache-tier-l3" => Ok(Self::CacheTierL3),
            "misaligned-splits" => Ok(Self::MisalignedSplits),
            "stlf-4k-alias" => Ok(Self::Stlf4kAlias),
            "false-sharing-ccx" => Ok(Self::FalseSharingCcx),
            "false-sharing-local" => Ok(Self::FalseSharingLocal),
            "dep-chain" => Ok(Self::DepChain),
            "dtlb-thrash" => Ok(Self::DtlbThrash),
            "itlb-icache-jit" => Ok(Self::ItlbIcacheJit),
            "opcache-thrash" => Ok(Self::OpcacheThrash),
            "atomic-lock-storm" => Ok(Self::AtomicLockStorm),
            "smt-contention" => Ok(Self::SmtContention),
            "smt-saturated" => Ok(Self::SmtSaturated),
            "ctxsw-storm" => Ok(Self::CtxswStorm),
            "ecoqos-throttled" => Ok(Self::EcoqosThrottled),
            "noisy-neighbor" => Ok(Self::NoisyNeighbor),
            "disk-io-stall" => Ok(Self::DiskIoStall),
            "healthy-compute" => Ok(Self::HealthyCompute),
            "synth-dxgi-gpu" => match args.get(1).map(String::as_str) {
                Some("--gpu-heavy") => Ok(Self::SynthDxgiGpuHeavy),
                Some("--windowed-composed") => Ok(Self::SynthDxgiWindowedComposed),
                other => Err(format!(
                    "synth-dxgi-gpu requires --gpu-heavy or --windowed-composed, got {other:?}"
                )),
            },
            "--helper-burn" => {
                let cores = args
                    .get(1)
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(2);
                Ok(Self::HelperBurn(cores))
            }
            other => Err(format!("unknown synth_bench subcommand: {other}")),
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::PointerChase => "pointer-chase",
            Self::SeqStream => "seq-stream",
            Self::BwSaturation => "bw-saturation",
            Self::BranchMispredict => "branch-mispredict",
            Self::CacheTierL2 => "cache-tier-l2",
            Self::CacheTierL3 => "cache-tier-l3",
            Self::MisalignedSplits => "misaligned-splits",
            Self::Stlf4kAlias => "stlf-4k-alias",
            Self::FalseSharingCcx => "false-sharing-ccx",
            Self::FalseSharingLocal => "false-sharing-local",
            Self::DepChain => "dep-chain",
            Self::DtlbThrash => "dtlb-thrash",
            Self::ItlbIcacheJit => "itlb-icache-jit",
            Self::OpcacheThrash => "opcache-thrash",
            Self::AtomicLockStorm => "atomic-lock-storm",
            Self::SmtContention => "smt-contention",
            Self::SmtSaturated => "smt-saturated",
            Self::CtxswStorm => "ctxsw-storm",
            Self::EcoqosThrottled => "ecoqos-throttled",
            Self::NoisyNeighbor => "noisy-neighbor",
            Self::DiskIoStall => "disk-io-stall",
            Self::SynthDxgiGpuHeavy => "synth-dxgi-gpu --gpu-heavy",
            Self::SynthDxgiWindowedComposed => "synth-dxgi-gpu --windowed-composed",
            Self::HealthyCompute => "healthy-compute",
            Self::HelperBurn(_) => "--helper-burn",
        }
    }
}

fn should_continue(started: Instant, duration_sec: Option<u64>) -> bool {
    duration_sec.is_none_or(|secs| started.elapsed().as_secs() < secs)
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Builds a single-cycle Fisher-Yates permutation of `node_count` cache-line-strided nodes.
pub fn build_cyclic_chase(node_count: usize, stride_u64s: usize, seed: u64) -> Vec<u64> {
    let mut order: Vec<usize> = (0..node_count).collect();
    let mut rng = seed;
    for i in (1..node_count).rev() {
        let j = (splitmix64(&mut rng) as usize) % (i + 1);
        order.swap(i, j);
    }
    let mut buf = vec![0u64; node_count * stride_u64s];
    for i in 0..node_count {
        let cur = order[i];
        let next = order[(i + 1) % node_count];
        buf[cur * stride_u64s] = (next * stride_u64s) as u64;
    }
    buf
}

#[inline(never)]
pub fn run_pointer_chase_loop(buf: &[u64], duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    let mut idx = 0usize;
    let mut acc = 0u64;
    while should_continue(started, duration_sec) {
        for _ in 0..4096 {
            idx = buf[idx] as usize;
            idx = buf[idx] as usize;
            idx = buf[idx] as usize;
            idx = buf[idx] as usize;
            acc = acc.wrapping_add(idx as u64);
        }
        black_box(acc);
    }
    acc
}

#[inline(never)]
pub fn run_seq_stream_loop(buf: &[u64], duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    let mut acc = 0u64;
    while should_continue(started, duration_sec) {
        let mut i = 0usize;
        while i + 8 <= buf.len() {
            acc = acc.wrapping_add(buf[i]).wrapping_add(buf[i + 8 - 1]);
            i += 8;
        }
        black_box(acc);
    }
    acc
}

#[inline(never)]
pub fn run_branch_mispredict_loop(duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    let mut s = 0x1234_5678_9ABC_DEF0u64;
    let mut acc = 0u64;
    type StepFn = fn(u64) -> u64;
    #[inline(never)]
    fn f0(x: u64) -> u64 {
        x.wrapping_add(3)
    }
    #[inline(never)]
    fn f1(x: u64) -> u64 {
        x.wrapping_mul(5) ^ 0x55
    }
    #[inline(never)]
    fn f2(x: u64) -> u64 {
        x.rotate_left(7).wrapping_add(11)
    }
    #[inline(never)]
    fn f3(x: u64) -> u64 {
        x.wrapping_sub(17) ^ 0xAA
    }
    let table: [StepFn; 4] = [f0, f1, f2, f3];
    while should_continue(started, duration_sec) {
        for _ in 0..8192 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            if black_box(s & 1) == 0 {
                acc = acc.wrapping_add(s.rotate_left(3));
            } else {
                acc = acc.wrapping_sub(s.rotate_right(5));
            }
            if black_box(s & 2) == 0 {
                acc ^= s >> 4;
            } else {
                acc = acc.wrapping_mul(3).wrapping_add(1);
            }
            let f = black_box(table[(s >> 2) as usize & 3]);
            acc = f(acc);
        }
        black_box(acc);
    }
    acc
}

#[inline(never)]
pub fn run_misaligned_splits_loop(duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    // 4 KiB L1-resident buffer; load 8-byte words straddling every 64B line boundary (offset 61).
    let mut buf = vec![0u8; 4096 + 128];
    for (i, b) in buf.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(37).wrapping_add(1);
    }
    let ptr = buf.as_ptr();
    let mut acc = 0u64;
    while should_continue(started, duration_sec) {
        let mut off = 61usize;
        while off < 4096 {
            // SAFETY: `off + 8 <= 4096 + 128 = buf.len()` for every iteration.
            let v = unsafe { ptr.add(off).cast::<u64>().read_unaligned() };
            acc = acc.wrapping_add(v);
            off += 64;
        }
        black_box(acc);
    }
    acc
}

#[inline(never)]
pub fn run_stlf_4k_alias_loop(duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    // 16 KiB L1-resident buffer; perform narrow u16/u32 stores immediately followed by
    // overlapping wider u64 loads plus 4 KiB-aliased store->load pairs.
    let mut buf = vec![0u8; 16384];
    let ptr = buf.as_mut_ptr();
    let mut acc = 0u64;
    let mut val = 1u32;
    while should_continue(started, duration_sec) {
        for _ in 0..4096 {
            for idx in 0..8usize {
                let base = idx * 64;
                // SAFETY: `base + 4096 + 8 < 16384` for `idx in 0..8`.
                unsafe {
                    ptr.add(base + 2).cast::<u32>().write_volatile(val);
                    let wide = ptr.add(base).cast::<u64>().read_volatile();
                    ptr.add(base + 4096).cast::<u64>().write_volatile(wide);
                    let aliased = ptr.add(base).cast::<u64>().read_volatile();
                    acc = acc.wrapping_add(aliased);
                }
                val = val.wrapping_add(1);
            }
        }
        black_box(acc);
    }
    acc
}

#[inline(never)]
pub fn run_dep_chain_loop(duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    // Pure serial 3-cycle-latency integer multiply dependency chain (IPC ~ 0.33, Retiring ~ 5-10%).
    let mut x = black_box(0x1357_9BDF_2468_ACE1u64);
    let m1 = black_box(0x9E37_79B9_7F4A_7C15u64 | 1);
    let m2 = black_box(0xBF58_476D_1CE4_E5B9u64 | 1);
    while should_continue(started, duration_sec) {
        for _ in 0..16384 {
            x = x.wrapping_mul(m1);
            x = x.wrapping_mul(m2);
            x = x.wrapping_mul(m1);
            x = x.wrapping_mul(m2);
            x = x.wrapping_mul(m1);
            x = x.wrapping_mul(m2);
            x = x.wrapping_mul(m1);
            x = x.wrapping_mul(m2);
        }
        black_box(x);
    }
    x
}

#[inline(never)]
pub fn run_healthy_compute_loop(duration_sec: Option<u64>) -> u64 {
    let started = Instant::now();
    // 8 independent ALU accumulators saturating Zen 2's 4 integer execution pipes (IPC > 2.8).
    let mut a0 = black_box(1u64);
    let mut a1 = black_box(2u64);
    let mut a2 = black_box(3u64);
    let mut a3 = black_box(4u64);
    let mut a4 = black_box(5u64);
    let mut a5 = black_box(6u64);
    let mut a6 = black_box(7u64);
    let mut a7 = black_box(8u64);
    while should_continue(started, duration_sec) {
        for _ in 0..32768 {
            a0 = a0.wrapping_add(3);
            a1 = a1.wrapping_add(5);
            a2 = a2.wrapping_add(7);
            a3 = a3.wrapping_add(11);
            a4 = a4.wrapping_add(13);
            a5 = a5.wrapping_add(17);
            a6 = a6.wrapping_add(19);
            a7 = a7.wrapping_add(23);
            a0 ^= a1;
            a2 ^= a3;
            a4 ^= a5;
            a6 ^= a7;
        }
        black_box(a0 ^ a2 ^ a4 ^ a6);
    }
    a0 ^ a1 ^ a2 ^ a3 ^ a4 ^ a5 ^ a6 ^ a7
}

#[inline(never)]
fn run_itlb_icache_jit(duration_sec: Option<u64>) -> io::Result<u64> {
    // Allocate 4096 * 4 KiB = 16 MiB RWX JIT buffer and build a random page-hopping cycle.
    // Every page runs a short x86-64 sled and `jmp rel32` to the next 4 KiB page.
    const PAGES: usize = 4096;
    const PAGE_SIZE: usize = 4096;
    let mut exec = ExecBuffer::allocate(PAGES * PAGE_SIZE)?;
    let mut order: Vec<usize> = (0..PAGES).collect();
    let mut rng = 0xCAFE_BABE_1234_5678u64;
    for i in (1..PAGES).rev() {
        let j = (splitmix64(&mut rng) as usize) % (i + 1);
        order.swap(i, j);
    }
    // Start at page 0 so calling buffer base enters the cycle cleanly.
    if let Some(pos0) = order.iter().position(|&p| p == 0) {
        order.rotate_left(pos0);
    }
    let buf = exec.as_mut_slice();
    // Fill with 1-byte NOPs (0x90) first.
    buf.fill(0x90);
    for (idx, &page) in order.iter().enumerate() {
        let base = page * PAGE_SIZE;
        // 3 bytes: `add eax, 1` (83 C0 01)
        buf[base] = 0x83;
        buf[base + 1] = 0xC0;
        buf[base + 2] = 0x01;
        if idx + 1 < PAGES {
            let next_base = order[idx + 1] * PAGE_SIZE;
            // `jmp rel32` at base + 3 (5 bytes; RIP after jump is base + 8).
            let rel = (next_base as isize) - ((base + 8) as isize);
            buf[base + 3] = 0xE9;
            buf[base + 4..base + 8].copy_from_slice(&(rel as i32).to_le_bytes());
        } else {
            // `ret` (0xC3) at end of full 4096-page walk.
            buf[base + 3] = 0xC3;
        }
    }
    exec.flush_icache();
    let started = Instant::now();
    let mut acc = 0u64;
    while should_continue(started, duration_sec) {
        // SAFETY: Buffer contains valid x86-64 `add eax, 1` / `jmp rel32` / `ret` code, flushed.
        acc = acc.wrapping_add(unsafe { exec.call_u64() });
        black_box(acc);
    }
    Ok(acc)
}

#[inline(never)]
fn run_opcache_thrash(duration_sec: Option<u64>) -> io::Result<u64> {
    // L2-resident (256 KiB) dense code exceeding Zen 2's 4K-uop Op-Cache (>40k uops)
    // using tiny 3-byte instructions (`add eax, 1` + short `jmp +0`) packed densely so it fits
    // well inside 512 KiB L2 (low DRAM/dTLB/iTLB) while overflowing the 4K Op-Cache.
    const SIZE: usize = 256 * 1024;
    let mut exec = ExecBuffer::allocate(SIZE)?;
    let buf = exec.as_mut_slice();
    // Emit ~240 KiB of `xor eax, 1` (3 bytes) + `add eax, 1` (3 bytes) + `jmp +0` (2 bytes: EB 00)
    // to generate ~90,000 uops with dense branch targets exceeding Op-Cache capacity.
    let mut pos = 0usize;
    let limit = SIZE - 16;
    while pos + 8 <= limit {
        buf[pos] = 0x83;
        buf[pos + 1] = 0xF0;
        buf[pos + 2] = 0x01; // xor eax, 1
        buf[pos + 3] = 0x83;
        buf[pos + 4] = 0xC0;
        buf[pos + 5] = 0x01; // add eax, 1
        buf[pos + 6] = 0xEB;
        buf[pos + 7] = 0x00; // jmp short +0
        pos += 8;
    }
    buf[pos] = 0xC3; // ret
    exec.flush_icache();
    let started = Instant::now();
    let mut acc = 0u64;
    while should_continue(started, duration_sec) {
        // SAFETY: Buffer contains valid x86-64 ALU + short jumps + `ret`, flushed.
        acc = acc.wrapping_add(unsafe { exec.call_u64() });
        black_box(acc);
    }
    Ok(acc)
}

#[repr(align(64))]
struct SharedLine {
    a: AtomicU64,
    b: AtomicU64,
}

fn run_false_sharing(cross_ccx: bool, duration_sec: Option<u64>) -> io::Result<()> {
    let topo = discover_topology();
    let (cpu_a, cpu_b) = if cross_ccx {
        topo.cross_ccx_pair().unwrap_or((0, 1))
    } else {
        topo.same_ccx_pair().unwrap_or((0, 2))
    };
    let line = Arc::new(SharedLine {
        a: AtomicU64::new(0),
        b: AtomicU64::new(0),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let line_b = Arc::clone(&line);
    let stop_b = Arc::clone(&stop);
    let t = thread::spawn(move || {
        let _ = pin_current_thread(cpu_b);
        while !stop_b.load(Ordering::Relaxed) {
            for _ in 0..4096 {
                line_b.b.fetch_add(1, Ordering::AcqRel);
            }
        }
    });
    let _ = pin_current_thread(cpu_a);
    let started = Instant::now();
    while should_continue(started, duration_sec) {
        for _ in 0..4096 {
            line.a.fetch_add(1, Ordering::AcqRel);
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = t.join();
    Ok(())
}

fn run_bw_saturation(duration_sec: Option<u64>) -> io::Result<()> {
    let topo = discover_topology();
    let cpus = topo.physical_primary_cpus(6);
    let count = cpus.len().max(1);
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    // 6 threads * 64 MiB = 384 MiB total (>256 MiB+) saturating dual-channel DDR4 bandwidth.
    for &cpu in cpus.iter().skip(1) {
        let stop_c = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let _ = pin_current_thread(cpu);
            let mut buf = vec![1u64; (64 * 1024 * 1024) / 8];
            let mut acc = 0u64;
            while !stop_c.load(Ordering::Relaxed) {
                for chunk in buf.as_chunks_mut::<8>().0 {
                    acc = acc.wrapping_add(chunk[0]);
                    chunk[0] = acc;
                }
                black_box(acc);
            }
        }));
    }
    if let Some(&cpu0) = cpus.first() {
        let _ = pin_current_thread(cpu0);
    }
    let mut buf = vec![1u64; (64 * 1024 * 1024) / 8];
    let started = Instant::now();
    let mut acc = count as u64;
    while should_continue(started, duration_sec) {
        for chunk in buf.as_chunks_mut::<8>().0 {
            acc = acc.wrapping_add(chunk[0]);
            chunk[0] = acc;
        }
        black_box(acc);
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn run_atomic_lock_storm(duration_sec: Option<u64>) -> io::Result<()> {
    let topo = discover_topology();
    let cpus = topo.physical_primary_cpus(4);
    let counter = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for &cpu in cpus.iter().skip(1) {
        let c = Arc::clone(&counter);
        let s = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let _ = pin_current_thread(cpu);
            while !s.load(Ordering::Relaxed) {
                for _ in 0..4096 {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
    }
    if let Some(&cpu0) = cpus.first() {
        let _ = pin_current_thread(cpu0);
    }
    let started = Instant::now();
    while should_continue(started, duration_sec) {
        for _ in 0..4096 {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn run_smt_contention(duration_sec: Option<u64>) -> io::Result<()> {
    let topo = discover_topology();
    let (sib_a, sib_b) = topo.first_smt_pair().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "host topology has no SMT sibling pair",
        )
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_b = Arc::clone(&stop);
    let t = thread::spawn(move || {
        let _ = pin_current_thread(sib_b);
        let mut acc = 1u64;
        while !stop_b.load(Ordering::Relaxed) {
            for _ in 0..16384 {
                acc = acc.wrapping_mul(3).wrapping_add(7);
            }
            black_box(acc);
        }
    });
    let _ = pin_current_thread(sib_a);
    let _ = run_healthy_compute_loop(duration_sec);
    stop.store(true, Ordering::Relaxed);
    let _ = t.join();
    Ok(())
}

fn run_smt_saturated(duration_sec: Option<u64>) -> io::Result<()> {
    let topo = discover_topology();
    let cpus = if topo.logical_cpus.is_empty() {
        vec![0]
    } else {
        topo.logical_cpus
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for &cpu in cpus.iter().skip(1) {
        let stop_c = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let _ = pin_current_thread(cpu);
            let mut acc = cpu as u64 + 1;
            while !stop_c.load(Ordering::Relaxed) {
                for _ in 0..16384 {
                    acc = acc.wrapping_add(5) ^ (acc.rotate_left(3));
                }
                black_box(acc);
            }
        }));
    }
    let _ = pin_current_thread(cpus[0]);
    let _ = run_healthy_compute_loop(duration_sec);
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn run_ctxsw_storm(duration_sec: Option<u64>) -> io::Result<()> {
    // 4 threads ping-ponging on 4 Win32 auto-reset Events -> >60k ctx switches/s + >=40% sync wait.
    let events: Vec<Arc<WinEvent>> = (0..4)
        .map(|i| WinEvent::new_auto_reset(i == 0).map(Arc::new))
        .collect::<io::Result<Vec<_>>>()?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for i in 1..4 {
        let my_ev = Arc::clone(&events[i]);
        let next_ev = Arc::clone(&events[(i + 1) % 4]);
        let s = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                my_ev.wait();
                next_ev.set();
            }
        }));
    }
    let started = Instant::now();
    while should_continue(started, duration_sec) {
        events[0].wait();
        events[1].set();
    }
    stop.store(true, Ordering::Relaxed);
    for ev in &events {
        ev.set();
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn run_noisy_neighbor(duration_sec: Option<u64>) -> io::Result<()> {
    let mut helper = ChildGuard::spawn_self_helper(&["--helper-burn", "2"])?;
    let topo = discover_topology();
    if let Some(&cpu) = topo.physical_primary_cpus(3).last() {
        let _ = pin_current_thread(cpu);
    }
    let _ = run_healthy_compute_loop(duration_sec);
    helper.stop();
    Ok(())
}

fn run_helper_burn(cores: usize, duration_sec: Option<u64>) {
    let topo = discover_topology();
    let cpus = topo.physical_primary_cpus(cores);
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for &cpu in cpus.iter().skip(1) {
        let s = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let _ = pin_current_thread(cpu);
            let mut acc = 1u64;
            while !s.load(Ordering::Relaxed) {
                for _ in 0..32768 {
                    acc = acc.wrapping_add(7) ^ acc.rotate_left(1);
                }
                black_box(acc);
            }
        }));
    }
    if let Some(&cpu0) = cpus.first() {
        let _ = pin_current_thread(cpu0);
    }
    let _ = run_healthy_compute_loop(duration_sec);
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
}

fn run_disk_io_stall(duration_sec: Option<u64>) -> io::Result<()> {
    // 64 MiB unbuffered temp file in %TEMP% using 1 MiB sector-aligned blocks.
    let tmp = UnbufferedTempFile::create("zen2top_synth_io")?;
    let mut buf = AlignedBuffer::new(1024 * 1024)?;
    for (i, b) in buf.as_mut_slice().iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(13);
    }
    for _ in 0..64 {
        let _ = tmp.write_aligned(buf.as_slice())?;
    }
    let started = Instant::now();
    let mut acc = 0u64;
    while should_continue(started, duration_sec) {
        tmp.rewind()?;
        for _ in 0..64 {
            if !should_continue(started, duration_sec) {
                break;
            }
            let n = tmp.read_aligned(buf.as_mut_slice())?;
            if n > 0 {
                acc = acc.wrapping_add(u64::from(buf.as_slice()[0]));
            }
        }
        black_box(acc);
    }
    Ok(())
}

/// Executes the selected synthetic benchmark workload.
pub fn execute(kind: BenchmarkKind, duration_sec: Option<u64>) -> io::Result<()> {
    match kind {
        BenchmarkKind::PointerChase => {
            // 128 MiB / 64 B = 2,097,152 nodes (8 u64s per cache line).
            let buf = build_cyclic_chase(2 * 1024 * 1024, 8, 0xA1B2_C3D4_E5F6_0718);
            black_box(run_pointer_chase_loop(&buf, duration_sec));
            Ok(())
        }
        BenchmarkKind::SeqStream => {
            // 128 MiB sequential scan.
            let mut buf = vec![0u64; (128 * 1024 * 1024) / 8];
            for (i, v) in buf.iter_mut().enumerate() {
                *v = i as u64;
            }
            black_box(run_seq_stream_loop(&buf, duration_sec));
            Ok(())
        }
        BenchmarkKind::BwSaturation => run_bw_saturation(duration_sec),
        BenchmarkKind::BranchMispredict => {
            black_box(run_branch_mispredict_loop(duration_sec));
            Ok(())
        }
        BenchmarkKind::CacheTierL2 => {
            // 256 KiB / 64 B = 4096 nodes (fits in 512 KiB L2, misses 32 KiB L1D).
            let buf = build_cyclic_chase(4096, 8, 0x1111_2222_3333_4444);
            black_box(run_pointer_chase_loop(&buf, duration_sec));
            Ok(())
        }
        BenchmarkKind::CacheTierL3 => {
            // 8 MiB / 64 B = 131,072 nodes (fits in 16 MiB CCX L3, misses 512 KiB L2).
            let buf = build_cyclic_chase(131_072, 8, 0x5555_6666_7777_8888);
            black_box(run_pointer_chase_loop(&buf, duration_sec));
            Ok(())
        }
        BenchmarkKind::MisalignedSplits => {
            black_box(run_misaligned_splits_loop(duration_sec));
            Ok(())
        }
        BenchmarkKind::Stlf4kAlias => {
            black_box(run_stlf_4k_alias_loop(duration_sec));
            Ok(())
        }
        BenchmarkKind::FalseSharingCcx => run_false_sharing(true, duration_sec),
        BenchmarkKind::FalseSharingLocal => run_false_sharing(false, duration_sec),
        BenchmarkKind::DepChain => {
            black_box(run_dep_chain_loop(duration_sec));
            Ok(())
        }
        BenchmarkKind::DtlbThrash => {
            // 140,000 * 4 KiB = 573 MiB resident working set (>512 MiB), touching 1 cache line
            // per 4 KiB page (140,000 * 64 B = 8.96 MiB < 16 MiB L3) to isolate L2 dTLB misses.
            let buf = build_cyclic_chase(140_000, 512, 0x9999_AAAA_BBBB_CCCC);
            black_box(run_pointer_chase_loop(&buf, duration_sec));
            Ok(())
        }
        BenchmarkKind::ItlbIcacheJit => {
            black_box(run_itlb_icache_jit(duration_sec)?);
            Ok(())
        }
        BenchmarkKind::OpcacheThrash => {
            black_box(run_opcache_thrash(duration_sec)?);
            Ok(())
        }
        BenchmarkKind::AtomicLockStorm => run_atomic_lock_storm(duration_sec),
        BenchmarkKind::SmtContention => run_smt_contention(duration_sec),
        BenchmarkKind::SmtSaturated => run_smt_saturated(duration_sec),
        BenchmarkKind::CtxswStorm => run_ctxsw_storm(duration_sec),
        BenchmarkKind::EcoqosThrottled => {
            let _ = enable_ecoqos_and_idle_priority();
            black_box(run_healthy_compute_loop(duration_sec));
            Ok(())
        }
        BenchmarkKind::NoisyNeighbor => run_noisy_neighbor(duration_sec),
        BenchmarkKind::DiskIoStall => run_disk_io_stall(duration_sec),
        BenchmarkKind::SynthDxgiGpuHeavy => run_dxgi(DxgiMode::GpuHeavy, duration_sec),
        BenchmarkKind::SynthDxgiWindowedComposed => {
            run_dxgi(DxgiMode::WindowedComposed, duration_sec)
        }
        BenchmarkKind::HealthyCompute => {
            black_box(run_healthy_compute_loop(duration_sec));
            Ok(())
        }
        BenchmarkKind::HelperBurn(cores) => {
            run_helper_burn(cores, duration_sec);
            Ok(())
        }
    }
}

/// Helper for tests verifying bounded sleep without busy-spinning.
pub fn brief_yield() {
    thread::sleep(Duration::from_millis(1));
}
