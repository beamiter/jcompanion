#!/usr/bin/env python3
"""Run the exact daemon's fixed Responses probes with one shared spend cap."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import tempfile


ENDPOINT = "https://api.openai.com/v1/responses"
MAX_BUDGET_MICRO_USD = 10_000
CANCEL_ONLY_BUDGET_MICRO_USD = 2_000
CANCEL_AFTER_MS = 300
CANCEL_FIXTURE = ("api.cancel", dict(stream=True), 1, "Cancelled")
FIXTURES = (
    ("api.text", dict(decision="v1", structured_outputs=False), 1, "reply_verified"),
    ("api.strict", dict(stream=True), 1, "strict_schema_verified"),
    ("api.read_tools", dict(tools=True), 2, "tool_and_strict_schema_verified"),
    CANCEL_FIXTURE,
)
USAGE_FIELDS = ("input_tokens", "output_tokens", "total_tokens", "cache_read_tokens",
                "cache_write_30m_tokens", "cache_write_12h_tokens")
TYPED_ERROR = re.compile(r"jcompaniond fail-closed: ([a-zA-Z][a-zA-Z0-9_]{0,59})")


def read_profile(directory):
    file = directory / "provider.json"
    for path, kind in ((directory, stat.S_ISDIR), (file, stat.S_ISREG)):
        meta = path.lstat()
        if not kind(meta.st_mode) or meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
            raise ValueError("the input profile and provider.json must be private and owned")
    with file.open("rb") as stream:
        data = stream.read(8193)
    if len(data) > 8192:
        raise ValueError("the provider configuration exceeds the daemon's size limit")
    source = json.loads(data)
    if not isinstance(source, dict):
        raise ValueError("provider.json must contain an object")
    if source.get("endpoint", ENDPOINT) != ENDPOINT:
        raise ValueError("the live checks require the official Responses endpoint")
    credential = source.get("credential", {})
    if not isinstance(credential, dict):
        raise ValueError("credential reference must contain an object")
    if credential.get("source") == "file" and set(credential) == {"source", "path"}:
        if not Path(credential["path"]).is_absolute():
            raise ValueError("use an absolute credential file reference")
    elif credential != {"source": "secret_service"}:
        raise ValueError("use an explicit credential file or Secret Service reference")
    model = source.get("model", "")
    if not isinstance(model, str) or re.fullmatch(r"[a-zA-Z0-9_:.-]{1,128}", model) is None:
        raise ValueError("provide a model with a built-in Standard price")
    # Configure a fixed role and built-in prices. Do not inherit active modes,
    # account-specific price overrides, tools, or prompts from the input profile.
    return dict(enabled=True, provider="openai_responses", endpoint=ENDPOINT, model=model,
                reasoning_effort="low", decision="v2", structured_outputs=True,
                max_output_tokens=384, timeout_ms=15_000, max_requests_per_session=1,
                proactivity="quiet", tools=False, stream=False, credential=credential)


def invoke(candidate, profile, config, env, flags):
    file = profile / "provider.json"
    with os.fdopen(os.open(file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as stream:
        json.dump(config, stream)
    with subprocess.Popen([candidate, "--provider-check", profile, *flags], env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                          start_new_session=True) as process:
        watchdog_seconds = config["timeout_ms"] * config["max_requests_per_session"] / 1000 + 6
        try:
            output, diagnostics = process.communicate(timeout=watchdog_seconds)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.communicate()
            if isinstance(error, KeyboardInterrupt):
                raise
            return [], "probe_timeout", process.returncode
    typed = TYPED_ERROR.fullmatch(diagnostics.strip())
    try:
        events = [json.loads(line) for line in output.splitlines()]
    except ValueError:
        return [], "invalid_probe_output", process.returncode
    if any(not isinstance(event, dict) for event in events):
        return [], "invalid_probe_output", process.returncode
    error = typed[1] if typed else ("unclassified_probe_failure" if process.returncode else None)
    return events, error, process.returncode


def nonnegative(value):
    return type(value) is int and value >= 0


def read_ledger(profile):
    path = profile / "usage-ledger.json"
    if not path.is_file():
        return dict(spent_micro_usd=0, monthly_spent_micro_usd=0, unknown_billing=0,
                    active_reserve_micro_usd=0, open_reservations=0)
    data = json.loads(path.read_text())
    ledger = {field: data[field] for field in ("spent_micro_usd", "monthly_spent_micro_usd", "unknown_billing")}
    amounts = [row["micro_usd"] for row in data["reserved"].values()]
    if not all(map(nonnegative, (*ledger.values(), *amounts))):
        raise ValueError("invalid usage ledger amounts")
    return dict(ledger, active_reserve_micro_usd=sum(amounts), open_reservations=len(amounts))


def checked_attempts(events, expected_stream):
    rows = []
    for event in events:
        if event.get("check") != "live":
            continue
        row = {field: event[field] for field in ("attempt", "stream", "elapsed_ms", "first_output_text_ms", "http",
                                                  "reserved_micro_usd", "accounting", "estimated_micro_usd")}
        elapsed, first = row["elapsed_ms"], row["first_output_text_ms"]
        if (row["attempt"] != len(rows) + 1 or row["stream"] is not expected_stream
                or not nonnegative(elapsed) or first is not None and (not nonnegative(first) or first > elapsed)
                or not all(map(nonnegative, (row["reserved_micro_usd"], row["estimated_micro_usd"])))
                or row["estimated_micro_usd"] > row["reserved_micro_usd"]
                or row["http"] is not None and (not nonnegative(row["http"]) or not 100 <= row["http"] <= 599)):
            raise ValueError("invalid request accounting receipt")
        usage = event.get("usage")
        mode = row["accounting"]
        if mode == "provider_usage":
            if not isinstance(usage, dict) or usage.get("service_tier", "default") != "default":
                raise ValueError("provider usage lacked the expected Standard tier")
            tokens = {field: usage[field] for field in USAGE_FIELDS}
            if (not all(map(nonnegative, tokens.values()))
                    or tokens["input_tokens"] + tokens["output_tokens"] != tokens["total_tokens"]
                    or sum(tokens[field] for field in USAGE_FIELDS[3:]) > tokens["input_tokens"]):
                raise ValueError("provider usage token totals or cache components are inconsistent")
            row["usage"] = tokens
        elif mode == "unknown_billing" and row["estimated_micro_usd"] == row["reserved_micro_usd"]:
            row["usage"] = None
        elif mode == "released_before_dispatch" and row["estimated_micro_usd"] == 0:
            row["usage"] = None
        else:
            raise ValueError("invalid settlement for a request without Standard usage")
        rows.append(row)
    return rows


def ledger_matches(before, after, rows, cap):
    expected = sum(row["estimated_micro_usd"] for row in rows)
    unknown = sum(row["accounting"] == "unknown_billing" for row in rows)
    return (after["open_reservations"] == 0 and after["active_reserve_micro_usd"] == 0
            and after["unknown_billing"] - before["unknown_billing"] == unknown
            and all(after[field] - before[field] == expected and after[field] <= cap
                    for field in ("spent_micro_usd", "monthly_spent_micro_usd")))


def verified(case, expected, rows, total, events, error, code):
    if len(rows) != total or any(row["reserved_micro_usd"] == 0 for row in rows):
        return False
    markers = [event["result"] for event in events if "result" in event]
    if case == "api.cancel":
        row = rows[0]
        return (code == 1 and error == expected and not markers and row["http"] is None
                and row["accounting"] == "unknown_billing" and row["elapsed_ms"] >= CANCEL_AFTER_MS - 10)
    return (code == 0 and error is None and markers == [expected]
            and all(row["http"] is not None and 200 <= row["http"] < 300
                    and row["accounting"] == "provider_usage" and row["usage"]["total_tokens"] > 0
                    for row in rows)
            and (case != "api.strict" or rows[0]["first_output_text_ms"] is not None))


def measure(args, report):
    config = read_profile(args.profile)
    config["timeout_ms"] = args.timeout_ms
    budget = args.budget_micro_usd
    binary = args.binary.resolve(strict=True)
    fixtures = (CANCEL_FIXTURE,) if args.cancel_only else FIXTURES
    if args.cancel_only:
        report["plan"] = dict(case="api.cancel", endpoint=ENDPOINT, model=config["model"],
                              max_requests=1, max_output_tokens=config["max_output_tokens"],
                              reasoning_effort=config["reasoning_effort"], stream=True,
                              synthetic_prompt="Say Eva is ready. This is a connectivity check.",
                              cancel_after_ms=CANCEL_AFTER_MS, timeout_ms=config["timeout_ms"],
                              max_cumulative_reserved_micro_usd=budget)
        if not args.live:
            # An offline plan verifies the binary and only reads the credential
            # reference in provider.json. It never starts a provider process.
            digest = hashlib.sha256(binary.read_bytes()).hexdigest()
            if digest != args.expected_sha256:
                raise ValueError("the daemon does not match the expected SHA-256")
            report.update(scope="local_plan", binary_sha256={"jcompaniond": digest})
            return True
    reserved_total = 0
    resume_from = args.after_strict or args.after_text
    if resume_from:
        count = 2 if args.after_strict else 1
        prior_bytes = resume_from.read_bytes()
        prior = json.loads(prior_bytes)
        prior_reserve = prior.get("cumulative_reserved_micro_usd")
        if (prior.get("schema") != "eva-candidate-probe/v1" or prior.get("scope") != "openai_live"
                or prior.get("binary_sha256", {}).get("jcompaniond") != args.expected_sha256
                or type(prior_reserve) is not int or not 0 < prior_reserve < budget
                or any(prior.get("cases", {}).get(case) != "passed" for case, *_ in FIXTURES[:count])):
            raise ValueError("resume requires the exact daemon's passing prefix and unused reservation budget")
        report["resumed_report_sha256"] = hashlib.sha256(prior_bytes).hexdigest()
        report["resumed_prior_reserved_micro_usd"] = prior_reserve
        reserved_total = prior_reserve
        fixtures = FIXTURES[count:]
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("EVA_COMPANION_", "OPENAI_", "SSH_"))}
    with tempfile.TemporaryDirectory(prefix="eva-live-provider-acceptance-") as temporary:
        profile = Path(temporary)
        candidate = profile / "jcompaniond"
        shutil.copyfile(binary, candidate)
        candidate.chmod(0o700)
        digest = hashlib.sha256(candidate.read_bytes()).hexdigest()
        if digest != args.expected_sha256:
            raise ValueError("the private daemon copy does not match the expected SHA-256")
        report["binary_sha256"] = {"jcompaniond": digest}
        events, error, code = invoke(candidate, profile, config, env, [])
        facts = [event for event in events if event.get("check") == "local"]
        ready = (code == 0 and error is None and len(facts) == 1 and len(events) == 1
                 and facts[0].get("known_price") is True and facts[0].get("credential_status") == "available"
                 and facts[0].get("model") == config["model"])
        report["local_check"] = {"passed": ready, "error": error, "exit_code": code}
        if not ready or not args.live:
            return ready
        report["model"] = config["model"]
        report["scope"] = "openai_live"
        before = read_ledger(profile)
        try:
            for case, overlay, total, expected in fixtures:
                # Divide unused upper-bound budget across the maximum number of
                # requests in this CLI invocation, even if earlier ones settle low.
                per_request = (budget - reserved_total) // total
                if per_request <= 0:
                    report["stop_reason"] = "reservation_cap_reached"
                    return False
                case_cap = per_request / 1_000_000
                effective = dict(config, **overlay, max_requests_per_session=total,
                                 daily_budget_usd=case_cap, monthly_budget_usd=case_cap)
                flags = ["--live"]
                if case == "api.cancel":
                    flags += ["--cancel-after-ms", str(CANCEL_AFTER_MS)]
                events, error, code = invoke(candidate, profile, effective, env, flags)
                after = read_ledger(profile)
                observation = dict(exit_code=code, error=error,
                                   allocated_per_request_micro_usd=per_request, ledger_after=after)
                report["observations"][case] = observation
                report["cases"][case] = "failed"
                rows = checked_attempts(events, effective["stream"])
                observation["attempts"] = rows
                reserved_total += sum(row["reserved_micro_usd"] for row in rows)
                if (reserved_total > budget or any(row["reserved_micro_usd"] > per_request for row in rows)
                        or not ledger_matches(before, after, rows, budget)
                        or not verified(case, expected, rows, total, events, error, code)):
                    return False
                report["cases"][case] = "passed"
                before = after
        finally:
            report.update(ledger=read_ledger(profile), cumulative_reserved_micro_usd=reserved_total)
        if not args.cancel_only:
            report["cases"]["api.usage"] = "passed"
        return True


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expected-sha256", required=True, help="verified SHA-256 of the daemon executable")
    parser.add_argument("--profile", type=Path, required=True, help="private provider.json with an explicit credential reference")
    parser.add_argument("--budget-micro-usd", type=int,
                        help="local reservation cap (defaults to 10000, or 2000 for --cancel-only)")
    parser.add_argument("--timeout-ms", type=int, default=15_000,
                        help="bounded provider deadline for each individual request")
    resume = parser.add_mutually_exclusive_group()
    resume.add_argument("--after-text", type=Path,
                        help="resume strict, tools and cancel after an exact passing text fixture")
    resume.add_argument("--after-strict", type=Path,
                        help="resume tools and cancel after passing exact text and strict fixtures")
    resume.add_argument("--cancel-only", action="store_true",
                        help="plan one cancellation probe, or execute only that POST with --live")
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--live", action="store_true",
                        help="opt in to one paid request for --cancel-only, or up to five otherwise")
    args = parser.parse_args()
    if args.budget_micro_usd is None:
        args.budget_micro_usd = CANCEL_ONLY_BUDGET_MICRO_USD if args.cancel_only else MAX_BUDGET_MICRO_USD
    if not 1 <= args.budget_micro_usd <= MAX_BUDGET_MICRO_USD:
        parser.error("the aggregate budget must be between 1 and 10000 micro-USD")
    if not 1000 <= args.timeout_ms <= 25_000:
        parser.error("provider timeout must be between 1000 and 25000 milliseconds")
    if re.fullmatch(r"[a-f0-9]{64}", args.expected_sha256) is None:
        parser.error("provide a lowercase 64-character SHA-256")
    report = {"schema": "eva-candidate-probe/v1", "scope": "local_preflight", "cases": {},
              "observations": {}, "budget_micro_usd": args.budget_micro_usd, "timeout_ms": args.timeout_ms}
    with args.report.open("x", encoding="utf-8") as output:
        try:
            report["passed"] = measure(args, report)
        except KeyboardInterrupt:
            report.update(passed=False, stopped="interrupted")
        except (OSError, ValueError, KeyError, TypeError):
            # Config, subprocess diagnostics and raw provider output are not
            # retained. Cases completed before a failure keep their evidence.
            report.update(passed=False, stopped="invalid_inputs_or_receipt")
        output.write(json.dumps(report, indent=2) + "\n")
    if args.cancel_only and not args.live and report["passed"]:
        print(json.dumps(report["plan"], sort_keys=True))
    raise SystemExit(0 if report["passed"] else 1)
