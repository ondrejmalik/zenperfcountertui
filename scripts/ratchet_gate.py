#!/usr/bin/env python3
"""Safety and lint-suppression checks with live negative controls.

Policy:
- Test counts are informational, never a floor.
- `core_cli_unsafe_blocks` (ceiling = 0): `crates/zen2top-core` and `crates/zen2top-cli` must remain 100% safe Rust.
- `platform_undocumented_unsafe` (ceiling = 0): Every `unsafe` construct in `crates/zen2top-platform`
  must have a `// SAFETY:` comment in its immediately preceding comment block.
- `lint_suppressions` (ceiling): Non-test `allow` and `expect` attribute count across workspace crates must not increase.
- `third_party/` and `prototype/` are excluded from workspace ratchet metrics.

Baseline updates require a valid existing v1 baseline and a passing measurement.
They can only tighten the lint ceiling; neither unsafe ceiling can be changed.

Usage:
    python scripts/ratchet_gate.py
    python scripts/ratchet_gate.py --update-baseline
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if os.name == "nt":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parents[1]
BASELINE_PATH = ROOT / "tests/data/ratchet-baseline.json"

TEST_FN_RE = re.compile(r"(?m)^\s*#\[test\]")
UNSAFE_RE = re.compile(r"(?<![\w#])unsafe\b")
ATTRIBUTE_RE = re.compile(
    r"#\s*!?\s*\[\s*(?:r#)?(?P<name>allow|expect|cfg_attr)\b"
)
SUPPRESS_RE = re.compile(r"(?<![\w#])(?:r#)?allow\s*\(")
META_PATH_RE = re.compile(
    r"\s*(?:r#)?(?P<path>[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)"
)
SAFETY_COMMENT_RE = re.compile(r"//\s*SAFETY:")
NON_CODE_RE = re.compile(
    r'//|/\*|(?:br|cr|r)(?P<hashes>\#*)"|(?:b|c)?"'
    r"|b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\r\n])'"
)
BLOCK_DELIMITER_RE = re.compile(r"/\*|\*/")

ZERO_UNSAFE_PREFIXES = ("crates/zen2top-core/", "crates/zen2top-cli/")
PLATFORM_PREFIX = "crates/zen2top-platform/"
HARD_ZERO_METRICS = ("core_cli_unsafe_blocks", "platform_undocumented_unsafe")
CEILING_METRICS = (*HARD_ZERO_METRICS, "lint_suppressions")
MEASURED_METRICS = ("test_functions", *CEILING_METRICS)


def mask_non_code(text: str) -> tuple[str, set[int]]:
    """Mask Rust comments and literals without moving tokens or line boundaries.

    This is a lexical check, not a Rust parser or proof about macro expansions.
    Retain only actual line comments as possible SAFETY documentation.
    """
    output = list(text)
    safety_lines: set[int] = set()
    pos = 0
    while match := NON_CODE_RE.search(text, pos):
        start, end = match.span()
        token = match.group()
        if token == "//":
            newline = text.find("\n", end)
            end = len(text) if newline == -1 else newline
            if SAFETY_COMMENT_RE.match(text, start):
                safety_lines.add(text.count("\n", 0, start))
        elif token == "/*":
            depth = 1
            while depth and (delimiter := BLOCK_DELIMITER_RE.search(text, end)):
                end = delimiter.end()
                depth += 1 if delimiter.group() == "/*" else -1
            if depth:
                end = len(text)
        elif match["hashes"] is not None:
            close = '"' + match["hashes"]
            closing = text.find(close, end)
            end = len(text) if closing == -1 else closing + len(close)
        elif token.endswith('"'):
            while end < len(text):
                char = text[end]
                end += 1
                if char == "\\":
                    end = min(end + 1, len(text))
                elif char == '"':
                    break
        # Character literals are fully consumed by NON_CODE_RE. Lifetimes
        # such as 'a are not character literals and remain in the source.
        output[start:end] = ["\n" if ch == "\n" else " " for ch in text[start:end]]
        pos = end
    return "".join(output), safety_lines


def count_unsafe_in_source(text: str) -> tuple[int, int]:
    """Return (total_unsafe, undocumented_unsafe) for a Rust source file.

    A `// SAFETY:` comment satisfies an `unsafe` line when it appears in the contiguous
    comment/attribute/blank header immediately preceding the `unsafe` line (or on the same line).
    """
    code, safety_lines = mask_non_code(text)
    lines = code.splitlines()
    total = 0
    undocumented = 0
    for match in UNSAFE_RE.finditer(code):
        i = code.count("\n", 0, match.start())
        total += 1
        if i in safety_lines:
            continue
        found_safety = False
        j = i - 1
        while j >= 0:
            prev = lines[j].strip()
            if j in safety_lines and not prev:
                found_safety = True
                break
            if not prev:
                j -= 1
                continue
            if prev.startswith("#[") or prev.startswith("#!["):
                j -= 1
                continue
            break
        if not found_safety:
            undocumented += 1
    return total, undocumented


def count_non_test_suppressions(text: str) -> int:
    """Conservatively count suppressions in source files, including inline tests.

    A lexical scan cannot establish Rust item scope. Do not let a cfg attribute
    turn the remainder of a production file into an unchecked region. Keep
    the existing lexical allow count unchanged; for expect, recognize only
    direct meta items and recurse through cfg_attr so nested arguments to
    unrelated attributes are not suppressions.
    """
    code, _ = mask_non_code(text)
    total = 0
    for attribute in ATTRIBUTE_RE.finditer(code):
        start = code.index("[", attribute.start())
        end = find_matching_delimiter(code, start, "[", "]")
        if end != -1:
            attribute_text = code[start : end + 1]
            name = attribute.group("name")
            if name in {"allow", "cfg_attr"}:
                total += len(SUPPRESS_RE.findall(attribute_text))
            if name in {"expect", "cfg_attr"}:
                total += count_expect_suppressions_in_meta_item(code, start + 1, end)
    return total


def find_matching_delimiter(text: str, start: int, opening: str, closing: str) -> int:
    """Return the matching delimiter index, or -1 for an incomplete group."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    if start >= len(text) or pairs.get(opening) != closing or text[start] != opening:
        return -1
    expected = [closing]
    for pos in range(start + 1, len(text)):
        char = text[pos]
        if char in pairs:
            expected.append(pairs[char])
        elif char in pairs.values():
            if not expected or char != expected[-1]:
                return -1
            expected.pop()
            if not expected:
                return pos
    return -1


def split_top_level_commas(text: str, start: int, end: int) -> list[tuple[int, int]]:
    """Split a meta-item list at commas outside nested delimiter groups."""
    parts = []
    item_start = start
    pairs = {"(": ")", "[": "]", "{": "}"}
    expected = []
    for pos in range(start, end):
        char = text[pos]
        if char in pairs:
            expected.append(pairs[char])
        elif char in pairs.values():
            if expected and char == expected[-1]:
                expected.pop()
        elif char == "," and not expected:
            parts.append((item_start, pos))
            item_start = pos + 1
    parts.append((item_start, end))
    return parts


def count_expect_suppressions_in_meta_item(code: str, start: int, end: int) -> int:
    """Count direct expect items and nested cfg_attr branches."""
    pending = [(start, end)]
    total = 0
    while pending:
        item_start, item_end = pending.pop()
        match = META_PATH_RE.match(code, item_start, item_end)
        if match is None:
            continue
        path = match.group("path")
        open_paren = match.end()
        while open_paren < item_end and code[open_paren].isspace():
            open_paren += 1
        if open_paren >= item_end or code[open_paren] != "(":
            continue
        close_paren = find_matching_delimiter(code, open_paren, "(", ")")
        if close_paren == -1 or close_paren > item_end:
            continue
        if path == "expect":
            total += 1
        elif path == "cfg_attr":
            arguments = split_top_level_commas(code, open_paren + 1, close_paren)
            pending.extend(arguments[1:])
    return total


def tracked_workspace_rust_files(root: Path = ROOT) -> list[tuple[str, Path]]:
    res = subprocess.run(["git", "ls-files", "-z"], cwd=root, capture_output=True, check=True)
    out: list[tuple[str, Path]] = []
    for rel in filter(None, res.stdout.decode("utf-8").split("\0")):
        if not rel.startswith("crates/") or not rel.endswith(".rs"):
            continue
        p = root / rel
        if p.exists():
            out.append((rel, p))
    return out


def measure_metrics(root: Path = ROOT) -> dict[str, int]:
    test_fns = 0
    core_cli_unsafe = 0
    platform_undoc_unsafe = 0
    lint_suppressions = 0

    for rel, path in tracked_workspace_rust_files(root):
        text = path.read_text(encoding="utf-8")
        test_fns += len(TEST_FN_RE.findall(text))
        if "/tests/" not in rel:
            lint_suppressions += count_non_test_suppressions(text)
        total_u, undoc_u = count_unsafe_in_source(text)
        if rel.startswith(ZERO_UNSAFE_PREFIXES):
            core_cli_unsafe += total_u
        elif rel.startswith(PLATFORM_PREFIX):
            platform_undoc_unsafe += undoc_u

    return {
        "test_functions": test_fns,
        "core_cli_unsafe_blocks": core_cli_unsafe,
        "platform_undocumented_unsafe": platform_undoc_unsafe,
        "lint_suppressions": lint_suppressions,
    }


def valid_count(value: object) -> bool:
    return type(value) is int and value >= 0


def validate_baseline(baseline: object) -> list[str]:
    if not isinstance(baseline, dict):
        return ["ratchet: baseline must be a JSON object"]
    errors = []
    if set(baseline) != {"version", "min_metrics", "max_metrics"}:
        errors.append("ratchet: baseline must contain exactly version, min_metrics and max_metrics")
    if type(baseline.get("version")) is not int or baseline["version"] != 1:
        errors.append("ratchet: unsupported baseline version (expected integer 1)")
    for section in ("min_metrics", "max_metrics"):
        limits = baseline.get(section)
        if not isinstance(limits, dict):
            errors.append(f"ratchet: {section} must be a JSON object")
            continue
        allowed = MEASURED_METRICS if section == "min_metrics" else CEILING_METRICS
        for key, value in limits.items():
            if key not in allowed:
                errors.append(f"ratchet: unknown {section} metric `{key}`")
            if not valid_count(value):
                errors.append(f"ratchet: {section} metric `{key}` must be a nonnegative integer")
        if section == "max_metrics":
            for key in CEILING_METRICS:
                if key not in limits:
                    errors.append(f"ratchet: required ceiling `{key}` missing")
                elif key in HARD_ZERO_METRICS and limits[key] != 0:
                    errors.append(f"ratchet: immutable ceiling `{key}` must be zero")
        else:
            for key in HARD_ZERO_METRICS:
                if key in limits and limits[key] != 0:
                    errors.append(f"ratchet: minimum for `{key}` conflicts with immutable zero ceiling")
    return errors


def evaluate_ratchet(baseline: object, current: dict[str, int]) -> list[str]:
    errors = validate_baseline(baseline)
    invalid = bool(errors)
    for key in MEASURED_METRICS:
        if key not in current or not valid_count(current[key]):
            errors.append(f"ratchet: missing or invalid measured metric `{key}` (fail-closed)")
            invalid = True
        elif key in HARD_ZERO_METRICS and current[key] != 0:
            errors.append(f"ratchet regression: `{key}` increased from immutable ceiling 0 to {current[key]}")
    if invalid:
        return errors
    for key, floor in baseline["min_metrics"].items():
        if key == "test_functions":
            continue
        if current[key] < floor:
            errors.append(f"ratchet regression: `{key}` dropped from {floor} to {current[key]}")
    for key, ceiling in baseline["max_metrics"].items():
        if key not in HARD_ZERO_METRICS and current[key] > ceiling:
            errors.append(f"ratchet regression: `{key}` increased from {ceiling} to {current[key]}")
    return errors


def negative_control() -> bool:
    sample_base = {
        "version": 1,
        "min_metrics": {},
        "max_metrics": {
            "core_cli_unsafe_blocks": 0,
            "platform_undocumented_unsafe": 0,
            "lint_suppressions": 0,
        },
    }
    sample_bad = {
        "test_functions": 8,
        "core_cli_unsafe_blocks": 1,
        "platform_undocumented_unsafe": 2,
        "lint_suppressions": 1,
    }
    if len(evaluate_ratchet(sample_base, sample_bad)) != 3:
        return False
    weakened = {**sample_base, "max_metrics": {"lint_suppressions": 1}}
    if not evaluate_ratchet(weakened, sample_bad):
        return False

    documented_sample = (
        "// SAFETY: handle is valid for the duration of this call.\n"
        "#[inline]\n"
        "unsafe { close_handle(h); }\n"
    )
    undocumented_sample = "fn bad() {\n    unsafe { close_handle(h); }\n}\n"
    if count_unsafe_in_source(documented_sample) != (1, 0):
        return False
    if count_unsafe_in_source(undocumented_sample) != (1, 1):
        return False
    if count_non_test_suppressions("#[cfg(test)]\nmod tests {}\n#[allow(dead_code)]\nfn production() {}") != 1:
        return False
    for source in (
        "#[expect(dead_code, unused_variables)]\nfn production() {}",
        "#[cfg_attr(windows, cfg_attr(debug_assertions, expect(dead_code)))]\nfn production() {}",
    ):
        count = count_non_test_suppressions(source)
        measured = {
            "test_functions": 0,
            "core_cli_unsafe_blocks": 0,
            "platform_undocumented_unsafe": 0,
            "lint_suppressions": count,
        }
        if count != 1 or evaluate_ratchet(sample_base, measured) != [
            "ratchet regression: `lint_suppressions` increased from 0 to 1"
        ]:
            return False
    return True


def unique_object(pairs: list[tuple[str, object]]) -> dict:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def load_baseline(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object)


def write_baseline(path: Path, baseline: dict, current: dict[str, int]) -> None:
    payload = {
        **baseline,
        "max_metrics": {key: current[key] for key in CEILING_METRICS},
    }
    # The caller has already checked the existing baseline and measurements.
    # Write beside the target and replace only after the entire JSON is written.
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w", encoding="utf-8", dir=path.parent, delete=False,
        ) as handle:
            temporary = Path(handle.name)
            handle.write(json.dumps(payload, indent=2) + "\n")
        os.replace(temporary, path)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, default=BASELINE_PATH)
    parser.add_argument("--update-baseline", action="store_true")
    args = parser.parse_args()

    if not negative_control():
        print("ratchet_gate: negative_control() failed!", file=sys.stderr)
        return 1

    try:
        baseline = load_baseline(args.baseline)
    except (OSError, ValueError) as error:
        print(f"ratchet_gate: cannot read required safety baseline {args.baseline}: {error}", file=sys.stderr)
        return 1

    current = measure_metrics(ROOT)
    errors = evaluate_ratchet(baseline, current)
    for err in errors:
        print(f"::error::{err}", file=sys.stderr)
    if errors:
        return 1
    if args.update_baseline:
        try:
            write_baseline(args.baseline, baseline, current)
        except OSError as error:
            print(f"ratchet_gate: cannot update baseline {args.baseline}: {error}", file=sys.stderr)
            return 1
        print(f"ratchet_gate: updated {args.baseline} -> {current}")
        return 0
    print(f"ratchet_gate: PASS ({current}; negative control passed).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
