#!/usr/bin/env python3
"""Opt-in Responses timing for the three configured model roles and a fixed fixture."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile


def summarize(values):
    ordered = sorted(values)
    return {
        "p50": statistics.median(ordered),
        "p95": ordered[math.ceil(len(ordered) * 0.95) - 1],
    }


def measure(args):
    profile = args.profile.absolute()
    provider = profile / "provider.json"
    for path in (profile, provider):
        metadata = path.lstat()
        if path.is_symlink() or metadata.st_uid != os.geteuid() or metadata.st_mode & 0o077:
            raise ValueError("The profile and provider configuration must be privately owned")
    with provider.open("rb") as stream:
        data = stream.read(8193)
    if len(data) > 8192:
        raise ValueError("The provider configuration exceeds the daemon limit")
    config = json.loads(data)
    if config.get("credential", {}).get("source") not in ("file", "secret_service"):
        raise ValueError("Use a credential file or Secret Service reference for live tests")
    config.update(enabled=True, stream=True, proactivity="quiet",
                  daily_budget_usd=min(config.get("daily_budget_usd") or 0.01, 0.01))
    for role in (config.get("roles") or {}).values():
        role["stream"] = True

    report = {"schema": 1, "scope": "Real Responses fixed strict connection fixture",
              "connections": "fresh curl process per sample",
              "cache_request_mode": "explicit_no_breakpoints" if config.get("disable_prompt_cache") else "provider_default",
              "requested_samples_per_role": args.samples, "roles": {}, "passed": True}
    with tempfile.TemporaryDirectory(prefix="eva-live-model-timing-") as temporary:
        sandbox = Path(temporary)
        candidate = sandbox / "jcompaniond"
        shutil.copyfile(args.binary.resolve(strict=True), candidate)
        candidate.chmod(0o700)
        report["daemon_sha256"] = hashlib.sha256(candidate.read_bytes()).hexdigest()
        with os.fdopen(os.open(sandbox / "provider.json", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as stream:
            json.dump(config, stream)
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("EVA_COMPANION_", "OPENAI_", "SSH_"))}
        for role in args.roles:
            observed = []
            for _ in range(args.samples):
                run = subprocess.run([str(candidate), "--provider-check", str(sandbox), "--role", role,
                                      "--live", "--connection-fixture"], env=env, capture_output=True,
                                     text=True, timeout=25, check=False)
                events = [json.loads(line) for line in run.stdout.splitlines() if line.startswith("{")]
                sample = next((event for event in events if event.get("check") == "live"), {})
                ready = any(event.get("result") == "connection_fixture_verified" for event in events)
                passed = run.returncode == 0 and ready and sample.get("first_output_text_ms") is not None
                status = run.stderr.strip().removeprefix("jcompaniond fail-closed: ")
                clean = status.replace("_", "").isascii() and status.replace("_", "").isalnum()
                observed.append(dict(sample, passed=passed, exit_code=run.returncode,
                                     error=status if not passed and clean else None))
                if not passed:
                    report["passed"] = False
                    break
            completed = [sample for sample in observed if sample["passed"]]
            report["roles"][role] = {
                "samples": observed,
                "completed_samples": len(completed),
                "first_output_text_ms": summarize([sample["first_output_text_ms"] for sample in completed]) if len(completed) >= 3 else None,
                "transport_complete_ms": summarize([sample["elapsed_ms"] for sample in completed]) if len(completed) >= 3 else None,
            }
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--profile", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=5, choices=range(1, 6))
    parser.add_argument("--roles", nargs="+", choices=("fast", "work", "deep"), default=("fast", "work", "deep"))
    parser.add_argument("--live", action="store_true", required=True)
    args = parser.parse_args()
    if len(set(args.roles)) != len(args.roles):
        parser.error("Specify each model role at most once")
    evidence = measure(args)
    args.report.write_text(json.dumps(evidence, indent=2) + "\n")
    raise SystemExit(0 if evidence["passed"] else 1)
