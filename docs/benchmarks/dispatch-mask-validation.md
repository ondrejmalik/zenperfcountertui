# Zen 2 dispatch mask validation — Ryzen 5 3600X

## Method

On 2026-12-13, AMDuProfPcm collected raw core PMCs on logical CPU 4
(AMD Family 17h model 71h, Matisse). Each INI uses one hardware group of
at most six programmable counters, fixed APERF, and CntMask=1 for all
AE/AF events. Counts are normalized by the sum of APERF over accepted
complete sample intervals. The workloads are pinned to CPU 4, but the
counts include other work scheduled there. No multiplexing is used.

Run with the PMCs free:

```powershell
python scripts/dispatch_mask_sweep.py --duration 3 --repeat 1
python scripts/dispatch_mask_sweep.py --duration 3 --repeat 2 --rob-only
```

The initial known-good AF/08 control failed with CountMode configuration
error 12 while PMCs were contended. After no zen2top/uProf collector was
running, a hardware-only `AMDuProfPcm -r` control succeeded. No process or
service was terminated. Both subsequent sweeps completed successfully.

## Results

The first sweep covers all eight bits of both events, plus combined-mask
candidates. Values below are percent of measured active cycles. This is
one run per workload/group, not a simultaneous comparison across groups.
See [the full numerical summary](dispatch-mask-sweep-3600x.json).

| UMask | AE ALU | AE DRAM chase | AF ALU | AF DRAM chase |
|---|---:|---:|---:|---:|
| 01 | 21.276 | 0.253 | 0.009 | 0.002 |
| 02 | 0.002 | 0.001 | 0.041 | 0.0003 |
| 04 | 0.163 | 0.022 | 2.309 | 0.111 |
| 08 | 0.0003 | 0.00002 | 12.479 | 0.108 |
| 10 | 0.045 | 0.336 | 0.012 | 87.892 |
| 20 | <0.001 | <0.001 | 0.275 | 0.059 |
| 40 | <0.001 | <0.001 | 0.480 | 10.433 |
| 80 | <0.001 | <0.001 | 12.688 | 0.088 |
| FF | 22.714 | 0.541 | 14.373 | 90.906 |
| 7F | — | — | 14.286 | 91.825 |
| 5F | — | — | 13.452 | 91.623 |
| 3F | — | — | 13.959 | 81.772 |
| BF | — | — | 13.638 | 86.962 |

All encodings collected successfully; that alone does not establish a
resource meaning for each bit. In particular AF/80 responds but is absent
from the Matisse-specific published event table, and may be an alias or
otherwise undefined. Exclude it from production masks. Small nonzero
counts may include unrelated work; ALU and dependent-load signatures do
not isolate every AE resource.

The second sweep compares 32 and 320 NOPs following each dependent DRAM
load and an LFENCE, keeping the load chain and working set fixed. Long
NOP windows increase reorder pressure without allocating many destination
registers. Two paired runs (reversed order on round two) produce these
medians; see [the individual results](dispatch-mask-rob-3600x.json).

| Counter | 32 NOPs | 320 NOPs |
|---|---:|---:|
| AF/08 | 0.011 | 0.018 |
| AF/10 | 0.004 | 0.011 |
| **AF/20** | **0.025** | **73.531** |
| AF/40 | 0.028 | 0.049 |
| AF/7F | 0.067 | 73.606 |
| AE/01 | 0.034 | 0.071 |

The AF/20 response reproduces in both runs (74.035% and 73.027% with the
long window). AF/40 does not exhibit that response. This supports AF/20
as retirement-token stall cycles, not instantaneous ROB occupancy.

## Production masks

Use the [Zen 2-specific Linux event table](https://lists.openwall.net/linux-kernel/2020/03/16/1170),
whose AF masks were explicitly revised to the Matisse PPR 56176 Rev 3.06.
The older Family 17h event layout is not interchangeable with Matisse.

* Backend roll-up: AE/FF and AF/7F, CntMask=1. The union is bounded by the
  maximum and capped sum of the two measurements when concurrent; with
  mux scaling these are estimates, not guaranteed simultaneous bounds.
* Zero-mux resource pack: AF/20 (ROB), AF/5F (INT/AGU), AE/02 (load
  queue), AE/04 (store queue), AE/01 (integer PRF), AE/40 (FP scheduler).
* AF/5F excludes AF/20 and includes the other documented AF masks,
  including AF/40 (SC AGU). It does not sum separately counted events.
* The dedicated RTSS preset includes all six resource observations;
  32/36 programmable slots on this CPU, six groups (5-Mux). Old AF/08,
  ALU-only and combined PRF samples have distinct raw identities and
  cannot satisfy the new metric definitions.

These are dispatch-resource stall measurements. Neither the aggregate
nor the resource percentages represent an exclusive partition of all
CPU cycles, complete backend-bound slots, or queue occupancy.

## End-to-end collector checks

The rebuilt zen2top binary produced ten accepted 500 ms samples for
each zero-mux preset on CPU 4. Backend 6Q reported 75.259% ROB stalls
for the long NOP-window workload, with all six resource values present.
Pipeline reported AF/7F at 91.062% and an AE/AF union estimate of
91.062–93.164% for the dependent DRAM chase.

The actual RTSS streaming path (`--rtss --headless --duration 10
--interval-ms 500`) published four valid successive Windows PerfLib
samples. System-wide ROB readings ranged from 24.016% to 35.312%,
and the backend lower estimate from 28.814% to 37.349%; the publisher
exited successfully. These are system-wide, multiplexed observations,
not directly comparable to the single-CPU zero-mux results.

The separate bounded headless capture using the RTSS preset timed out
at both 500 and 1000 ms. This remains unverified; the successful live
stream does not prove that the bounded-report path works. The initial
integration attempt also required a hardware-only reset of both core
and L3 PMCs, rather than only core PMCs. The ten-sample captures are
shorter than the diagnostic advisor's ten-second evidence gate.
See [integration evidence](dispatch-mask-integration-3600x.json).

## Six-group live sampling follow-up

The expanded RTSS preset exposed the old six-group fallback of 500 ms.
On the same Ryzen 5 3600X, live `AMDuProfPcm top` measurements with the
same six-group core configuration gave the following timing results:

| Requested period | Mux slice | Rows | Mean interval | Min–max interval | Mean Hz |
|---|---:|---:|---:|---:|---:|
| 144 ms | 2 ms | 69 | 142.941 ms | 104–257 ms | 6.996 |
| 150 ms | 5 ms | 67 | 149.136 ms | 107–219 ms | 6.705 |
| 192 ms | 16 ms | 34 | 192.576 ms | 127–227 ms | 5.193 |

Use 150 ms as the default: it completes five whole rotations of the six
groups with 5 ms slices, avoiding the more aggressive 2 ms timing for a
small frequency gain. The rebuilt zen2top streaming RTSS path delivered
60 raw rows at a mean interval of 150.136 ms (6.661 Hz, range 108–215 ms).
All 42 PerfLib readings (seven counters across six checks) were valid and
the publisher exited successfully. These short captures demonstrate live
compatibility, not a long-duration overhead or jitter guarantee. They do
not establish that bounded report collection with the RTSS preset works.
