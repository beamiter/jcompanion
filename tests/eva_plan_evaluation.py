#!/usr/bin/env python3
"""Run the Eva text plan's fixed tests against an isolated daemon and provider fixtures."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from ipc_contracts import SESSION


TESTS = Path(__file__).resolve().parent
ROOT = TESTS.parent
IPC_SUITES = {
    "cognition_contracts.py": "Scoped follow-ups and grants, cancellation, grounding, budget and notices",
    "delegation_contracts.py": "Exact task handoffs, duplicate receipts and unknown outcomes",
    "goal_memory_contracts.py": "Task watches and reviewed memory corrections",
    "provider_controls.py": "Explicit per-turn models, profile-wide pause, and bounded connection tests",
    "proactivity_contracts.py": "Scoped temporary suppression, late reply cancellation, and offline task receipts",
    "history_contracts.py": "Cross-host scope, lock screen and bounded history",
    "tool_contracts.py": "Read-only tool loops and one-use selection dependencies",
}


def snapshot(binary, destination):
    shutil.copyfile(binary.resolve(strict=True), destination)
    destination.chmod(0o700)
    return hashlib.sha256(destination.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--workspace-binary", type=Path)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    report = {
        "schema": "eva-plan-evaluation/v1",
        "scope": "Real local daemon IPC with simulated providers, plus locked Rust tests",
        "live_api_acceptance": "unverified",
        "native_desktop_acceptance": "unverified",
        "workspace_recovery": "unverified",
        "ipc": {},
    }
    env = dict(os.environ, XDG_SESSION_ID=SESSION)
    env.pop("SSH_CONNECTION", None)
    env.pop("SSH_TTY", None)
    with tempfile.TemporaryDirectory(prefix="eva-plan-evaluation-") as workdir:
        workdir = Path(workdir)
        binary = workdir / "jcompaniond"
        report["daemon_sha256"] = snapshot(args.binary, binary)
        for script, coverage in IPC_SUITES.items():
            evidence_file = workdir / (Path(script).stem + ".json")
            result = subprocess.run([
                sys.executable, str(TESTS / script), "--binary", str(binary),
                "--report", str(evidence_file),
            ], cwd=ROOT, env=env, check=False)
            evidence = json.loads(evidence_file.read_text()) if evidence_file.exists() else None
            report["ipc"][script] = {
                "coverage": coverage,
                "exit_code": result.returncode,
                "evidence": evidence,
                "passed": (result.returncode == 0 and bool(evidence and evidence["passed"])
                           and evidence["binary_sha256"] == report["daemon_sha256"]),
            }
        if args.workspace_binary:
            workspace = workdir / "jterm-sessiond"
            workspace_hash = snapshot(args.workspace_binary, workspace)
            evidence_file = workdir / "workspace-recovery.json"
            recovery = subprocess.run([
                sys.executable, str(TESTS / "handoff_workspace_recovery.py"),
                "--binary", str(binary), "--workspace-binary", str(workspace),
                "--report", str(evidence_file),
            ], cwd=ROOT, env=env, check=False)
            evidence = json.loads(evidence_file.read_text()) if evidence_file.exists() else None
            report["workspace_recovery"] = {
                "evidence": evidence, "exit_code": recovery.returncode,
                "passed": recovery.returncode == 0 and bool(
                    evidence and evidence["passed"]
                    and evidence["daemon_sha256"] == report["daemon_sha256"]
                    and evidence["workspace_sha256"] == workspace_hash),
            }
    rust = subprocess.run([
        "cargo", "test", "--locked", "--offline", "-p", "companion-openai", "-p",
        "companion-cognition", "-p", "jcompaniond",
    ], cwd=ROOT, check=False)
    report["rust"] = {
        "packages": ["companion-openai", "companion-cognition", "jcompaniond"],
        "coverage": "Responses SSE, cancellation, provider errors, cache pricing and runtime state",
        "exit_code": rust.returncode,
    }
    report["passed"] = rust.returncode == 0 and all(result["passed"] for result in report["ipc"].values())
    if args.workspace_binary:
        report["passed"] = report["passed"] and report["workspace_recovery"]["passed"]
    args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
