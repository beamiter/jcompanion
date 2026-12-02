#!/usr/bin/env python3
"""Plan or measure Responses timing and billing for configured model roles."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import stat
import statistics
import tempfile

from live_provider_acceptance import (
    ENDPOINT, MAX_BUDGET_MICRO_USD, checked_attempts, invoke, ledger_matches,
    read_ledger, verified,
)

ROLES = ("fast", "work", "deep")
BEFORE_REQUEST = {
    "InvalidConfig", "RoleUnavailable", "UnsupportedCapability", "CredentialMissing",
    "CredentialUnsafe", "CredentialUnavailable", "provider_disabled", "provider_price_unknown",
    "provider_profile_in_use", "budget_exhausted",
}


def summarize(values):
    ordered = sorted(values)
    return {
        "p50": statistics.median(ordered),
        "p95": ordered[math.ceil(len(ordered) * 0.95) - 1],
    }


def timing_config(profile, roles, budget):
    provider = profile / "provider.json"
    for path, kind in ((profile, stat.S_ISDIR), (provider, stat.S_ISREG)):
        metadata = path.lstat()
        if not kind(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_mode & 0o077:
            raise ValueError("The profile and provider configuration must be privately owned")
    with provider.open("rb") as stream:
        data = stream.read(8193)
    if len(data) > 8192:
        raise ValueError("The provider configuration exceeds the daemon limit")
    config = json.loads(data)
    if not isinstance(config, dict) or config.get("endpoint", ENDPOINT) != ENDPOINT:
        raise ValueError("Timing requires an official Responses profile")
    credential = config.get("credential")
    if (isinstance(credential, dict) and credential.get("source") == "file"
            and set(credential) == {"source", "path"} and isinstance(credential["path"], str)):
        if not Path(credential["path"]).is_absolute():
            raise ValueError("Use an absolute credential file reference")
    elif credential != {"source": "secret_service"}:
        raise ValueError("Use a credential file or Secret Service reference for live tests")

    configured = config.get("roles")
    configured = {} if configured is None else configured
    if not isinstance(configured, dict) or any(role is not None and not isinstance(role, dict)
                                               for role in configured.values()):
        raise ValueError("Model roles must be configured objects")
    models = {}
    for role in roles:
        selected = configured.get(role)
        model = config.get("model") if selected is None and role == "work" else (selected or {}).get("model")
        if not isinstance(model, str) or not re.fullmatch(r"[a-zA-Z0-9_:.-]{1,128}", model):
            raise ValueError(f"No valid configured model for {role}")
        models[role] = model

    for field, maximum in (("daily_budget_usd", 1000), ("monthly_budget_usd", 30000)):
        limit = config.get(field)
        if limit is None:
            continue
        if type(limit) not in (float, int) or not 0 < limit <= maximum:
            raise ValueError(f"Invalid {field}")
        rounded_limit = math.floor(limit * 1_000_000 + 0.5)
        if not rounded_limit:
            raise ValueError(f"Invalid {field}")
        budget = min(budget, rounded_limit)
    config.update(enabled=True, stream=True, structured_outputs=True, tools=False,
                  proactivity="quiet", timeout_ms=15000, max_requests_per_session=1)
    for role in configured.values():
        if role is not None:
            role.update(stream=True, structured_outputs=True, tools=False)
    return config, models, budget


def sample(candidate, profile, config, env, role, model, remaining):
    # Each invocation has a fresh ledger. The runner carries reconciled charges
    # across invocations, including the full reserve when billing is unknown.
    cap = remaining / 1_000_000
    effective = dict(config, daily_budget_usd=cap, monthly_budget_usd=cap)
    profile.mkdir(mode=0o700)
    before = read_ledger(profile)
    try:
        events, error, code = invoke(candidate, profile, effective, env,
                                     ["--role", role, "--live", "--connection-fixture"])
    except (OSError, UnicodeError):
        events, error, code = [], "unclassified_probe_failure", None
    result = dict(passed=False, exit_code=code, error=error, accounting_verified=False, attempts=[])
    try:
        after = read_ledger(profile)
        result["ledger"] = after
        rows = checked_attempts(events, True)
        observations = [event for event in events if event.get("check") == "live"]
        local = [event for event in events if event.get("check") == "local"]
        if (len(rows) > 1 or (rows and (len(local) != 1 or local[0].get("model") != model
                or local[0].get("role") != role or local[0].get("known_price") is not True
                or local[0].get("credential_status") != "available" or observations[0].get("model") != model
                or observations[0].get("fixture") != "connection"))
                or any(not 0 < row["reserved_micro_usd"] <= remaining for row in rows)
                or not ledger_matches(before, after, rows, remaining)):
            raise ValueError("Probe receipts and fresh usage ledger disagree")
        # A process can die before it prints a receipt. Never certify that
        # execution as zero spend when the transport outcome is unknown.
        if not rows and (code != 1 or error not in BEFORE_REQUEST):
            raise ValueError("Probe ended without attributable usage evidence")
        passed = verified("api.strict", "connection_fixture_verified", rows, 1, events, error, code)
        result.update(accounting_verified=True, attempts=rows, passed=passed)
    except (KeyError, TypeError, ValueError):
        result["error"] = "unreconciled_probe_receipts"
    return result


def summarize_role(model, observed):
    completed = [probe["attempts"][0] for probe in observed if probe["passed"]]
    attempts = [row for probe in observed for row in probe["attempts"]]
    sent = sum(row["accounting"] != "released_before_dispatch" for row in attempts)
    failed = sent - len(completed)
    return dict(model=model, samples=observed, completed_samples=len(completed),
                accounted_provider_attempts=sent, failed_provider_attempts=failed,
                probes_without_accounted_provider_attempt=len(observed) - sent,
                provider_failure_rate=failed / sent if sent else None,
                reserved_micro_usd=sum(row["reserved_micro_usd"] for row in attempts),
                settled_micro_usd=sum(row["estimated_micro_usd"] for row in attempts),
                unknown_billing=sum(row["accounting"] == "unknown_billing" for row in attempts),
                first_output_text_ms=summarize([row["first_output_text_ms"] for row in completed]) if len(completed) >= 3 else None,
                transport_complete_ms=summarize([row["elapsed_ms"] for row in completed]) if len(completed) >= 3 else None)


def measure(args):
    config, models, budget = timing_config(args.profile.absolute(), args.roles, args.budget_micro_usd)
    binary = args.binary.resolve(strict=True)
    report = dict(schema=2, scope="openai_live" if args.live else "local_plan", endpoint=ENDPOINT,
                  fixture="strict connection", connections="fresh curl process per sample",
                  cache_request_mode="explicit_no_breakpoints" if config.get("disable_prompt_cache") else "provider_default",
                  requested_samples_per_role=args.samples, models=models,
                  max_requests=args.samples * len(models), batch_exposure_limit_micro_usd=budget,
                  roles={}, passed=True)
    with tempfile.TemporaryDirectory(prefix="eva-live-model-timing-") as temporary:
        sandbox = Path(temporary)
        candidate = sandbox / "jcompaniond"
        shutil.copyfile(binary, candidate)
        candidate.chmod(0o700)
        digest = hashlib.sha256(candidate.read_bytes()).hexdigest()
        if args.expected_sha256 is not None and digest != args.expected_sha256:
            raise ValueError("The private daemon copy does not match the expected SHA-256")
        report["daemon_sha256"] = digest
        if not args.live:
            return dict(report, live_requests=0)
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("EVA_COMPANION_", "OPENAI_", "SSH_"))}
        reserved = 0
        settled = 0
        for role, model in models.items():
            observed = []
            for index in range(args.samples):
                if settled == budget or "stop_reason" in report:
                    break
                probe = sample(candidate, sandbox / f"{role}-{index}", config, env, role, model, budget - settled)
                observed.append(probe)
                reserved += sum(row["reserved_micro_usd"] for row in probe["attempts"])
                settled += sum(row["estimated_micro_usd"] for row in probe["attempts"])
                if not probe["accounting_verified"]:
                    report["stop_reason"] = "unreconciled_probe_receipts"
                if not probe["passed"]:
                    break
            report["roles"][role] = summarize_role(model, observed)
        report["passed"] = all(row["completed_samples"] == args.samples for row in report["roles"].values())
        if settled == budget and not report["passed"]:
            report.setdefault("stop_reason", "batch_exposure_limit_reached")
        report["reconciled_reserved_micro_usd"] = reserved
        report["reconciled_settled_micro_usd"] = settled
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expected-sha256", help="expected SHA-256 of the measured executable")
    parser.add_argument("--profile", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--budget-micro-usd", type=int, default=MAX_BUDGET_MICRO_USD)
    parser.add_argument("--samples", type=int, default=5, choices=range(1, 6))
    parser.add_argument("--roles", nargs="+", choices=ROLES, default=ROLES)
    parser.add_argument("--live", action="store_true", help="send the fixed requests instead of preparing locally")
    args = parser.parse_args()
    if len(set(args.roles)) != len(args.roles):
        parser.error("Specify each model role at most once")
    if not 1 <= args.budget_micro_usd <= MAX_BUDGET_MICRO_USD:
        parser.error(f"Budget must be between 1 and {MAX_BUDGET_MICRO_USD} microdollars")
    evidence = measure(args)
    args.report.write_text(json.dumps(evidence, indent=2) + "\n")
    raise SystemExit(0 if evidence["passed"] else 1)
