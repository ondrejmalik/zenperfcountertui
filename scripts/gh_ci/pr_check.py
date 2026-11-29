#!/usr/bin/env python3
"""Validate PR documentation and local evidence against the exact diff."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import re
import sys

if os.name == "nt":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

if __package__:
    from .diff_size import DiffSize, git, measure_diff
    from ..bench_baab import EVIDENCE_FORMAT as BAAB_FORMAT, MAX_PAIRS, decode_blocks, evaluate_baab, strict_json
else:
    from diff_size import DiffSize, git, measure_diff
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from bench_baab import EVIDENCE_FORMAT as BAAB_FORMAT, MAX_PAIRS, decode_blocks, evaluate_baab, strict_json
FENCE = "`" * 3
EVIDENCE_FORMAT = "pr-ready v3"

HTML_COMMENT_RE = re.compile(r"<!--.*?-->", re.DOTALL)
HEADING_RE = re.compile(r"^##\s+(.+?)\s*$", re.MULTILINE)
SPEC_LINK_RE = re.compile(r"\bSpec:\s*#\d+\b", re.IGNORECASE)
FIXES_LINK_RE = re.compile(r"\b(?:Fixes|Closes|Resolves|Part of)\s+#\d+\b", re.IGNORECASE)
GOAL_ID_RE = re.compile(r"\b(?:G-\d+|off-goal)\b", re.IGNORECASE)
AI_MARK_RE = re.compile(r"🤖\s*Agent:\s*(?!<model>)(?!<Role>).{12,}")
PLACEHOLDER_RE = re.compile(
    r"^(?:n/?a|none|tbd|todo|placeholder|-|\*|\.\.\.|<[^>]+>|fixes\s*#?)$",
    re.IGNORECASE,
)

REQUIRED_PR_READY_KEYS = (
    "format",
    "commit",
    "base",
    "dirty",
    "env",
    "lockfile",
    "hygiene",
    "layers",
    "lint",
    "tests",
    "headless",
    "ratchet",
    "overall",
)
REQUIRED_PASS_GATES = (
    "lockfile",
    "hygiene",
    "layers",
    "lint",
    "tests",
    "headless",
    "ratchet",
    "overall",
)


@dataclass
class PrContext:
    body: str
    head_sha: str
    changed_files: list[str]
    labels: set[str]
    diff: DiffSize
    base_sha: str | None = None


def strip_comments(text: str) -> str:
    return HTML_COMMENT_RE.sub("", text)


def parse_sections(body: str) -> dict[str, str]:
    cleaned = strip_comments(body)
    matches = list(HEADING_RE.finditer(cleaned))
    sections: dict[str, str] = {}
    for idx, match in enumerate(matches):
        name = match.group(1).strip().lower()
        start = match.end()
        end = matches[idx + 1].start() if idx + 1 < len(matches) else len(cleaned)
        if name in sections:
            raise ValueError(f"Duplicate PR section: {name}")
        sections[name] = cleaned[start:end].strip()
    return sections


def extract_fenced_blocks(text: str, fence_lang: str) -> list[dict[str, str]]:
    pattern = re.compile(
        r"^" + re.escape(FENCE) + re.escape(fence_lang) + r"\s*\n(.*?)\n" + re.escape(FENCE) + r"\s*$",
        re.MULTILINE | re.DOTALL,
    )
    matches = list(pattern.finditer(text))
    # Count alternate Markdown fence spellings too: a second indented,
    # tilde-delimited or longer fence must not evade duplicate detection.
    openings = re.findall(
        r"(?m)^ {0,3}(?:`{3,}|~{3,})[ \t]*" + re.escape(fence_lang) + r"(?=[ \t\r\n]|$)[^\n]*$",
        text,
    )
    if len(matches) != len(openings):
        raise ValueError(f"Malformed {fence_lang} fence")
    blocks = []
    for match in matches:
        kv = {}
        for raw_line in match.group(1).splitlines():
            if not raw_line.strip():
                continue
            if ":" not in raw_line:
                raise ValueError(f"Malformed {fence_lang} field")
            key, val = raw_line.split(":", 1)
            key = key.strip().lower()
            if not key or key in kv:
                raise ValueError(f"Duplicate or empty {fence_lang} key: {key}")
            kv[key] = val.strip()
        blocks.append(kv)
    return blocks


def is_meaningful_prose(text: str, min_chars: int = 12) -> bool:
    lines = [ln.strip().lstrip("-* ").strip() for ln in text.splitlines() if ln.strip()]
    kept = [ln for ln in lines if ln and not PLACEHOLDER_RE.match(ln)]
    joined = " ".join(kept)
    return len(joined) >= min_chars


def validate_pr(ctx: PrContext) -> list[str]:
    errors: list[str] = []
    try:
        sections = parse_sections(ctx.body)
        all_evidence = extract_fenced_blocks(strip_comments(ctx.body), "pr-ready")
        evidence = extract_fenced_blocks(sections.get("self-check", ""), "pr-ready")
        benchmarks = extract_fenced_blocks(strip_comments(ctx.body), "baab")
    except ValueError as error:
        return [str(error)]

    # 1. Read-only doc guard (HANDOFF.md and docs/specs/)
    if "HANDOFF.md" in ctx.changed_files and "handoff-sync" not in ctx.labels:
        errors.append(
            "Worker PRs must not edit HANDOFF.md directly (causes merge conflicts); "
            "put state updates in `## Handoff notes` or use a `handoff-sync` PR."
        )
    if any(f.startswith("docs/specs/") for f in ctx.changed_files) and "spec-pr" not in ctx.labels:
        errors.append(
            "Worker PRs must not edit docs/specs/ directly unless labeled `spec-pr`."
        )

    # 2. Required prose sections (fail-closed against placeholders)
    what_why = sections.get("what and why", "")
    if not is_meaningful_prose(what_why, min_chars=15):
        errors.append("Missing or placeholder `## What and why` section.")
    if "off-goal" not in ctx.labels and not FIXES_LINK_RE.search(what_why):
        errors.append("`## What and why` must link a tracked issue (e.g., `Fixes #123`).")

    goal_sec = sections.get("goal alignment", "")
    if not GOAL_ID_RE.search(goal_sec):
        errors.append("`## Goal alignment` must cite a Goal ID from GOALS.md (e.g., `G-01`) or `off-goal`.")

    if not is_meaningful_prose(sections.get("tested", ""), min_chars=12):
        errors.append("Missing or placeholder `## Tested` section.")

    if not is_meaningful_prose(sections.get("not tested", ""), min_chars=12):
        errors.append(
            "Missing or placeholder `## Not tested` section. Explicitly state what was NOT exercised."
        )

    ai_sec = sections.get("ai use", "")
    if not AI_MARK_RE.search(ai_sec):
        errors.append("`## AI use` must end with a concrete `🤖 Agent: <Role> | <model> via <tool>: <summary>` line.")

    # 3. Commit-bound pr-ready evidence block
    if len(all_evidence) != 1 or len(evidence) != 1:
        errors.append("`## Self-check` must contain exactly one current `pr-ready` block, with no duplicate evidence elsewhere.")
        return errors
    block = evidence[0]

    for key in REQUIRED_PR_READY_KEYS:
        if not block.get(key):
            errors.append(f"`pr-ready` block missing required key `{key}` (fail-closed).")

    evidence_format = block.get("format")
    if evidence_format != EVIDENCE_FORMAT:
        errors.append(f"Current policy requires {EVIDENCE_FORMAT}; update the branch and regenerate evidence (got {evidence_format!r}).")

    commit_val = block.get("commit", "")
    if "(dirty)" in commit_val or block.get("dirty") != "false":
        errors.append("`pr-ready` evidence was generated on a dirty working tree; commit first and re-run.")
    elif commit_val != ctx.head_sha:
        errors.append(
            f"`pr-ready` commit `{commit_val}` does not match PR head SHA `{ctx.head_sha}`."
        )

    for gate in REQUIRED_PASS_GATES:
        val = block.get(gate, "")
        if val != "PASS":
            errors.append(f"`pr-ready` gate `{gate}` must be `PASS`, got `{val}`.")

    base = block.get("base", "")
    if not re.fullmatch(r"[0-9a-f]{40}", base) or (ctx.base_sha and base != ctx.base_sha):
        errors.append("Local evidence base must match the actual full merge-base SHA.")

    for key, actual in (("net_prod_loc", ctx.diff.production), ("non_prod_loc", ctx.diff.other)):
        value = block.get(key, "")
        if not value.isascii() or not value.isdecimal():
            errors.append(f"`pr-ready` `{key}` must be a non-negative integer.")
        elif int(value) != actual:
            errors.append(f"`pr-ready` reported {key}={value}, but CI measured {actual}.")
    if not is_meaningful_prose(sections.get("review scope", "")):
        errors.append("Describe the observable behavior and affected contracts in `## Review scope`.")
    if block.get("flake_3x") not in {"PASS", "NOT_APPLICABLE"}:
        errors.append("Flake reruns must pass when applicable; report unexecuted checks honestly.")
    if any(not path.lower().endswith(".md") for path in ctx.changed_files) and block.get("flake_3x") != "PASS":
        errors.append("Executable, test, configuration or workflow changes require three test reruns.")

    # 5. Optional B A A B benchmark block validation (fail-closed when present)
    for baab_block in benchmarks:
        if baab_block.get("format") != BAAB_FORMAT:
            errors.append(f"`baab` block format must be `{BAAB_FORMAT}`, got `{baab_block.get('format')}`.")
            continue
        if baab_block.get("dirty") != "false":
            errors.append("`baab` benchmark was captured on a dirty working tree.")
        b_head = baab_block.get("head_sha", "")
        if b_head != ctx.head_sha:
            errors.append(f"`baab` head_sha `{b_head}` does not match PR head SHA `{ctx.head_sha}`.")
        b_base = baab_block.get("base_sha", "")
        if not re.fullmatch(r"[0-9a-f]{40}", b_base) or (ctx.base_sha and b_base != ctx.base_sha):
            errors.append("BAAB base_sha must match the actual full merge-base SHA.")
        pairs = baab_block.get("pairs", "")
        if not pairs.isascii() or not pairs.isdecimal() or len(pairs) > 3 or not 6 <= int(pairs) <= MAX_PAIRS:
            errors.append(f"BAAB requires at least six valid pairs and at most {MAX_PAIRS}.")
        if baab_block.get("verdict") not in {"inconclusive", "negligible", "slower", "faster"}:
            errors.append("BAAB verdict is missing, invalid, or based on insufficient evidence.")
        if not baab_block.get("name") or not baab_block.get("env"):
            errors.append("BAAB requires a benchmark name and execution environment.")
        try:
            magnitude, unit = baab_block.get("diff", "").split(maxsplit=1)
            number = r"[-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?"
            match = re.fullmatch(rf"\[\s*({number})\s*,\s*({number})\s*\]", baab_block.get("ci95", ""))
            interval = [float(x) for x in match.groups()] if match else []
            if (unit != baab_block.get("unit") or not math.isfinite(float(magnitude)) or
                    not isinstance(interval, list) or len(interval) != 2 or
                    any(type(x) not in (int, float) or not math.isfinite(x) for x in interval) or
                    interval[0] > interval[1]):
                raise ValueError("invalid interval")
            mode = baab_block["mode"]
            blocks = decode_blocks(strict_json(baab_block["blocks"]), mode, unit)
            if not baab_block.get("metric"):
                raise ValueError("missing benchmark metric")
            result = evaluate_baab(
                blocks, metric=baab_block["metric"], mode=mode, unit=unit,
                abs_floor=float(baab_block["abs_floor"]), rel_floor=float(baab_block["rel_floor"]),
            )
            if str(result.pairs) != pairs or result.diff != float(magnitude) or result.ci95 != interval:
                errors.append("BAAB reported pairs, difference or interval contradicts the recorded blocks.")
            if result.verdict != baab_block.get("verdict"):
                errors.append("BAAB verdict contradicts recomputation from recorded blocks and policy thresholds.")
            if result.verdict == "slower" and "perf-override-approved" not in ctx.labels:
                errors.append("BAAB recomputed regression requires human `perf-override-approved` label.")
            if result.verdict == "inconclusive":
                errors.append("BAAB inconclusive: additional representative evidence required; not a performance pass.")
        except (KeyError, ValueError, TypeError, OverflowError) as error:
            errors.append(f"BAAB requires a finite difference, matching measurement mode and unit, ordered finite confidence interval, valid blocks and policy thresholds: {error}.")
        if baab_block.get("verdict") == "slower" and "perf-override-approved" not in ctx.labels:
            errors.append(
                "`baab` benchmark verdict is `slower` without human `perf-override-approved` label."
            )

    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--event-json", type=Path, default=None, help="GitHub event payload JSON path")
    args = parser.parse_args()

    event_path = args.event_json or (
        Path(os.environ["GITHUB_EVENT_PATH"]) if "GITHUB_EVENT_PATH" in os.environ else None
    )
    if not event_path or not event_path.exists():
        print("pr_check: no --event-json or GITHUB_EVENT_PATH supplied.", file=sys.stderr)
        return 2

    payload = json.loads(event_path.read_text(encoding="utf-8"))
    pr = payload.get("pull_request")
    if not pr:
        print("pr_check: event is not a pull_request; skipping.")
        return 0

    diff = measure_diff(pr["base"]["sha"], pr["head"]["sha"])
    summary = [
        f"**Net production Rust LOC (informational):** {diff.production}",
        f"**Other changed LOC (informational):** {diff.other}",
    ]
    for warning in diff.warnings:
        print(f"::warning::{warning}")
        summary.append(f"- **Anti-golfing review:** {warning}")
    print("\n".join(summary))
    if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary_path).open("a", encoding="utf-8") as out:
            out.write("\n\n".join(summary) + "\n")

    body = pr.get("body") or ""
    ctx = PrContext(
        body=body,
        head_sha=pr["head"]["sha"],
        changed_files=list(diff.files),
        labels={lbl["name"] for lbl in pr.get("labels", [])},
        diff=diff,
        base_sha=git("merge-base", pr["base"]["sha"], pr["head"]["sha"]).strip(),
    )
    errors = validate_pr(ctx)
    if errors:
        for err in errors:
            print(f"::error::{err}", file=sys.stderr)
        return 1
    print(f"pr_check: PASS (head={ctx.head_sha[:12]}, files={len(ctx.changed_files)}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
