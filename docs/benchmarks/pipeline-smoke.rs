//! Standalone CPU workload signatures for pipeline_smoke.py; no PMU access or Cargo dependency.
use std::{
    arch::asm,
    hint::black_box,
    io::{self, Write},
    time::{Duration, Instant},
};

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> isize;
    fn SetThreadAffinityMask(thread: isize, mask: usize) -> usize;
}

#[repr(C, align(64))]
struct Node {
    next: usize,
    padding: [u8; 56],
}

fn random(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

fn ring(bytes: usize) -> (Vec<Node>, [usize; 8]) {
    let n = bytes / 64;
    let mut order: Vec<_> = (0..n).collect();
    let mut seed = 0x9e3779b97f4a7c15;
    for i in (1..n).rev() {
        order.swap(i, random(&mut seed) as usize % (i + 1));
    }
    let mut nodes: Vec<Node> = (0..n)
        .map(|_| Node {
            next: 0,
            padding: [0; 56],
        })
        .collect();
    for i in 0..n {
        nodes[order[i]].next = order[(i + 1) % n];
    }
    let starts = std::array::from_fn(|i| order[i * n / 8]);
    (nodes, starts)
}

#[inline(never)]
fn alu(mut a: u64, mut b: u64, mut c: u64, mut d: u64, wide: bool) -> u64 {
    // Same four independent ALU dependencies; only instruction footprint differs.
    unsafe {
        if wide {
            asm!(".rept 65536", "add {a}, 3", "add {b}, 5", "add {c}, 7", "add {d}, 11", ".endr", a=inout(reg) a, b=inout(reg) b, c=inout(reg) c, d=inout(reg) d, options(nomem, nostack));
        } else {
            asm!(".rept 64", "add {a}, 3", "add {b}, 5", "add {c}, 7", "add {d}, 11", ".endr", a=inout(reg) a, b=inout(reg) b, c=inout(reg) c, d=inout(reg) d, options(nomem, nostack));
        }
    }
    a ^ b ^ c ^ d
}

#[inline(never)]
fn serial(mut x: u64) -> u64 {
    unsafe {
        asm!(".rept 256", "imul {x}, {x}, 3", ".endr", x=inout(reg) x, options(nomem, nostack));
    }
    x
}

#[inline(never)]
fn mixed(mut x: u64, mut y: u64) -> u64 {
    // Same 1 MiB instruction footprint as frontend, beyond the 512 KiB L2,
    // but three dependent multiplies per group constrain execution throughput.
    // Fetch pressure can remain high even when dispatch starvation is hidden.
    unsafe {
        asm!(".rept 65536", "imul {x}, {x}, 3", "imul {x}, {x}, 5", "imul {x}, {x}, 7", "add {y}, 11", ".endr", x=inout(reg) x, y=inout(reg) y, options(nomem, nostack));
    }
    x ^ y
}

#[inline(never)]
fn chase(nodes: &[Node], mut p: usize) -> usize {
    for _ in 0..8192 {
        p = unsafe { nodes.get_unchecked(p).next };
    }
    p
}

#[inline(never)]
fn chase_rob(nodes: &[Node], mut p: usize, large: bool) -> usize {
    // A long-latency dependent load holds retirement while NOPs consume
    // reorder entries without requiring additional destination registers.
    // The short control has the same load and fence but fewer NOPs.
    for _ in 0..8192 {
        unsafe {
            if large {
                asm!("shl {p}, 6", "mov {p}, [{base} + {p}]", ".rept 320", "nop", ".endr", "lfence", p=inout(reg) p, base=in(reg) nodes.as_ptr(), options(readonly, nostack));
            } else {
                asm!("shl {p}, 6", "mov {p}, [{base} + {p}]", ".rept 32", "nop", ".endr", "lfence", p=inout(reg) p, base=in(reg) nodes.as_ptr(), options(readonly, nostack));
            }
        }
    }
    p
}

#[inline(never)]
fn chase_mlp(nodes: &[Node], mut p: [usize; 8]) -> [usize; 8] {
    for _ in 0..1024 {
        // Eight independent chains hide a portion of the miss latency.
        for i in 0..8 {
            p[i] = unsafe { nodes.get_unchecked(p[i]).next };
        }
    }
    p
}

#[inline(never)]
fn branches(bytes: &[u8], mut x: u64) -> u64 {
    for &b in bytes {
        // Force a data-dependent conditional branch instead of a compiler cmov.
        unsafe {
            asm!("test {b}, 1", "jz 2f", "add {x}, 3", "jmp 3f", "2:", "add {x}, 5", "3:", b=in(reg_byte) b, x=inout(reg) x, options(nomem, nostack));
        }
    }
    x
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: workload <alu|frontend|mixed|serial|l3|l3-mlp|dram|dram-mlp|rob-small|rob-large|branch|branch-predictable|idle> <seconds> <logical-cpu-index>");
        std::process::exit(2);
    }
    let mode = args[1].as_str();
    let seconds: u64 = args[2].parse().expect("duration");
    let cpu: u32 = args[3].parse().expect("logical CPU index");
    let mask = 1usize
        .checked_shl(cpu)
        .expect("logical CPU index in group 0");
    assert_ne!(
        unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) },
        0,
        "affinity failed"
    );
    let bytes = match mode {
        "l3" | "l3-mlp" => 8 * 1024 * 1024,
        "dram" | "dram-mlp" | "rob-small" | "rob-large" => 128 * 1024 * 1024,
        _ => 0,
    };
    let (nodes, mut starts) = if bytes != 0 {
        ring(bytes)
    } else {
        (Vec::new(), [0; 8])
    };
    let bits = if mode == "branch" || mode == "branch-predictable" {
        let mut seed = 0xdeadbeef13579ace;
        (0..16384)
            .map(|_| {
                if mode == "branch" {
                    random(&mut seed) as u8 & 1
                } else {
                    0
                }
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    assert!(
        matches!(
            mode,
            "alu"
                | "frontend"
                | "mixed"
                | "serial"
                | "l3"
                | "l3-mlp"
                | "dram"
                | "dram-mlp"
                | "rob-small"
                | "rob-large"
                | "branch"
                | "branch-predictable"
                | "idle"
        ),
        "unknown mode"
    );
    println!("ready mode={mode} cpu={cpu} working_set_bytes={bytes} duration={seconds}s");
    io::stdout().flush().unwrap();
    let t = Instant::now();
    let duration = Duration::from_secs(seconds);
    let mut state = black_box(1u64);
    let mut batches = 0u64;
    let work_per_batch = match mode {
        "alu" | "serial" => 256,
        "frontend" | "mixed" => 262144,
        "l3" | "l3-mlp" | "dram" | "dram-mlp" | "rob-small" | "rob-large" => 8192,
        "branch" | "branch-predictable" => bits.len(),
        _ => 0,
    };
    while t.elapsed() < duration {
        state = match mode {
            "alu" | "frontend" => alu(
                state,
                state ^ 0x55,
                state ^ 0x99,
                state ^ 0xaa,
                mode == "frontend",
            ),
            "serial" => serial(state),
            "mixed" => mixed(state, state ^ 0xaa),
            "l3" | "dram" => {
                starts[0] = chase(&nodes, starts[0]);
                starts[0] as u64
            }
            "rob-small" | "rob-large" => {
                starts[0] = chase_rob(&nodes, starts[0], mode == "rob-large");
                starts[0] as u64
            }
            "l3-mlp" | "dram-mlp" => {
                starts = chase_mlp(&nodes, starts);
                starts.iter().fold(0, |a, &b| a ^ b) as u64
            }
            "branch" | "branch-predictable" => branches(&bits, state),
            "idle" => {
                std::thread::sleep(Duration::from_millis(100));
                state
            }
            _ => unreachable!(),
        };
        black_box(state);
        batches += 1;
    }
    println!(
        "done mode={mode} cpu={cpu} elapsed={:.3}s work_items={} checksum={}",
        t.elapsed().as_secs_f64(),
        batches * work_per_batch as u64,
        black_box(state)
    );
}
