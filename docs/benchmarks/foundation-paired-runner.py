"""Measure the unchanged five-workload probe in BAAB order and emit v2 evidence
using the exact candidate evaluator. External scratch archive, not a repo edit."""
import csv, ctypes, pathlib, statistics, subprocess, sys, json, hashlib
from ctypes import wintypes
from dataclasses import asdict
root = pathlib.Path(__file__).resolve().parent
base = "07d86e678071c278984b52ee10af5f826c2a7653"
head = "1d878bab654066beb44bf0d6e4d04cdbdcaa0752"
versions = {"A": "07d86e6", "B": "1d878bab"}
repo = root.parent / "zenperfcountertui-remediation"
sys.dont_write_bytecode = True
sys.path.insert(0, str(root / versions["B"] / "scripts"))
from bench_baab import evaluate_baab, format_markdown_report, observation, EVIDENCE_FORMAT
def git(*args):
    return subprocess.check_output(["git", "-C", str(repo), *args], text=True).strip()
def verify_source():
    if git("rev-parse", "HEAD") != head or git("status", "--porcelain"):
        raise RuntimeError("candidate source repo changed or dirty")
    if git("merge-base", base, head) != base:
        raise RuntimeError("unexpected merge base")
    for rev in versions.values():
        if (root/rev/"crates/zen2top-platform/examples/paired_probe.rs").read_bytes() != (root/"probe.rs").read_bytes():
            raise RuntimeError("probe differs between arms")
verify_source()
kernel = ctypes.WinDLL("kernel32", use_last_error=True)
kernel.GetCurrentProcess.restype = wintypes.HANDLE
kernel.GetProcessAffinityMask.argtypes = (wintypes.HANDLE, ctypes.POINTER(ctypes.c_size_t), ctypes.POINTER(ctypes.c_size_t))
kernel.SetProcessAffinityMask.argtypes = (wintypes.HANDLE, ctypes.c_size_t)
process = kernel.GetCurrentProcess()
allowed, system = ctypes.c_size_t(), ctypes.c_size_t()
if not kernel.GetProcessAffinityMask(process, ctypes.byref(allowed), ctypes.byref(system)):
    raise ctypes.WinError(ctypes.get_last_error())
mask = 4 if allowed.value & 4 else allowed.value & -allowed.value
if not kernel.SetProcessAffinityMask(process, mask):
    raise ctypes.WinError(ctypes.get_last_error())
print(f"parent affinity mask: {mask:#x}", flush=True)
def run(arm):
    executable = root / versions[arm] / "target/release/examples/paired_probe.exe"
    result = subprocess.run([str(executable)], check=True, capture_output=True, text=True)
    parsed = {}
    for name,n,ns,checksum in csv.reader(result.stdout.splitlines()):
        parsed[name] = (int(n),observation(float(ns)),int(checksum))
    if len(parsed) != 5:
        raise RuntimeError(f"unexpected output {parsed}")
    return parsed
blocks = {}
raw = []
expected = {}
for i in range(9):
    order = ("B", "A") if i % 2 == 0 else ("A", "B")
    pair = {}
    for arm in order:
        result = run(arm)
        for name,(n,ns,checksum) in result.items():
            if expected.setdefault(name, (n, checksum)) != (n, checksum):
                raise RuntimeError(f"checksum mismatch {name}")
            blocks.setdefault(name, []).append((arm, ns))
        pair[arm] = result
    raw.append({"pair": i+1, "order": order, "results": pair})
    (root/"raw-pairs.json").write_text(json.dumps(raw,indent=2,allow_nan=False)+"\n")
    print(f"pair {i+1} order={order}: "+" | ".join(f"{name} {pair['A'][name][1]:.3f}/{pair['B'][name][1]:.3f}" for name in expected),flush=True)
verify_source()
assert EVIDENCE_FORMAT == "baab v2"
reports = []
stats = {}
for name,values in blocks.items():
    # ns/op, zero absolute floor, final evaluator default 2% relative cap.
    result = evaluate_baab(values,metric="latency",unit="ns",abs_floor=0,rel_floor=0.02)
    reports.append(format_markdown_report(name,result,head_sha=head,base_sha=base,dirty=False,profile="release"))
    a,b = ([p["results"][arm][name][1] for p in raw] for arm in ("A","B"))
    stats[name] = {**asdict(result), "median_pair_ratio":statistics.median(y/x for x,y in zip(a,b)), "min_a":min(a),"max_a":max(a),"min_b":min(b),"max_b":max(b),"iterations":expected[name][0],"checksum":expected[name][1]}
    print(name,json.dumps(stats[name],allow_nan=False),flush=True)
(root/"baab-v2.md").write_text("\n\n".join(reports)+"\n",encoding="utf-8")
(root/"baab-v2.json").write_text(json.dumps({"base_sha":base,"head_sha":head,"affinity":mask,"probe_sha256":hashlib.sha256((root/"probe.rs").read_bytes()).hexdigest(),"stats":stats},indent=2,allow_nan=False)+"\n",encoding="utf-8")
sys.exit(1 if any(r["verdict"]=="slower" for r in stats.values()) else 0)
