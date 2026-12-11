#!/usr/bin/env python3
"""Compare Eva's production failure-review prompt on synthetic command failures.

Build with `cargo build -p companion-openai --example eva_failure_quality`.
Run the script with `--bridge` and `--budget-usd` to inspect the key-free plan.
Live reports contain local production acceptance and estimated provider usage.
Use the fixture rubrics to review the meaning of accepted replies separately.
"""

import argparse
from collections import defaultdict
from decimal import Decimal, InvalidOperation
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import stat
import subprocess
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, Request, build_opener

from eva_quality_campaign_budget import campaign_lock, campaign_totals


ENDPOINT = "https://api.openai.com/v1/responses"
FIXTURES = Path(__file__).parent / "fixtures" / "eva_failure_quality.json"
FIXTURE_SETS = {"manual": FIXTURES, "build-holdout": FIXTURES.with_name("eva_failure_build_holdout.json")}
PROFILES = (
    ("gpt-6-luna", "none", 256),
    ("gpt-6.2-sol", "medium", 768),
    ("gpt-6.2-astra", "high", 2048),
)
MAX_PROVIDER_BYTES = 1 << 20
QUOTA_ERRORS = {
    "api_key_spend_limit_exceeded", "credit_balance_exhausted", "insufficient_quota",
    "organization_spend_limit_exceeded", "organization_usage_limit_exceeded",
    "project_spend_limit_exceeded", "rate_limit_exceeded",
}


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def unique_members(pairs):
    fields = {}
    for key, value in pairs:
        if key in fields:
            raise ValueError("Duplicate JSON member")
        fields[key] = value
    return fields


def fixture_rows(raw=None):
    rows = json.loads(FIXTURES.read_bytes() if raw is None else raw, object_pairs_hook=unique_members)
    ids = set()
    for row in rows:
        if (set(row) != {"id", "exit_status", "command", "output", "expected"}
                or type(row["exit_status"]) is not int or row["exit_status"] == 0
                or not all(isinstance(row[k], str) for k in ("id", "command", "output", "expected"))
                or not row["id"] or row["id"] in ids or not row["command"] or not row["expected"]):
            raise ValueError("Invalid synthetic failure fixture")
        ids.add(row["id"])
    if not ids:
        raise ValueError("No synthetic failure fixtures")
    return rows


def production(bridge, commands):
    result = subprocess.run(
        [bridge], input=b"\n".join(map(encode, commands)) + b"\n",
        stdout=subprocess.PIPE, check=True, timeout=30,
    )
    replies = [json.loads(line) for line in result.stdout.splitlines()]
    if len(replies) != len(commands) or any("error" in reply for reply in replies):
        raise ValueError("Production adapter rejected a benchmark input")
    return replies


def build_plan(bridge, case_ids, repetitions, budget, fixture_set="manual"):
    raw_fixtures = FIXTURE_SETS[fixture_set].read_bytes()
    rows = fixture_rows(raw_fixtures)
    if case_ids:
        selected = set(case_ids)
        rows = [row for row in rows if row["id"] in selected]
        if len(rows) != len(case_ids):
            raise ValueError("Specify distinct case IDs from the fixture set")
    jobs = []
    for repeat in range(1, repetitions + 1):
        for row in rows:
            for model, effort, max_output in PROFILES:
                request = dict(op="request", model=model, reasoning_effort=effort,
                               max_output_tokens=max_output, exit_status=row["exit_status"],
                               command=row["command"], output=row["output"])
                jobs.append(dict(case=row["id"], repetition=repeat, request=request))
    requests = production(bridge, [job["request"] for job in jobs])
    for job, request in zip(jobs, requests, strict=True):
        body = request["body"]
        if (body.get("store") is not False or body.get("stream") is not False
                or body.get("model") != job["request"]["model"]
                or body.get("service_tier") != "default"
                or body.get("max_output_tokens") != job["request"]["max_output_tokens"]
                or any(key in body for key in ("tools", "background", "previous_response_id"))
                or body.get("prompt_cache_options") != {"mode": "explicit"}
                or type(request["reserved_micro_usd"]) is not int
                or request["reserved_micro_usd"] <= 0):
            raise ValueError("Unexpected production request settings")
        job.update(request)
    total = sum(job["reserved_micro_usd"] for job in jobs)
    if total > budget:
        raise ValueError(f"Plan requires {total} microUSD of reservations, budget is {budget}")
    plan = dict(schema="eva-failure-quality/v1", endpoint=ENDPOINT, repetitions=repetitions,
                bridge_sha256=hashlib.sha256(bridge.read_bytes()).hexdigest(),
                budget_micro_usd=budget, reserved_micro_usd=total,
                rubrics={row["id"]: row["expected"] for row in rows}, jobs=jobs)
    if fixture_set != "manual":
        plan["fixture_set"] = fixture_set
        plan["fixture_sha256"] = hashlib.sha256(raw_fixtures).hexdigest()
    return plan


class FixedEndpoint(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def read_key(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as secret:
        info = os.fstat(secret.fileno())
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or stat.S_IMODE(info.st_mode) != 0o600 or info.st_nlink != 1):
            raise ValueError("The key must be an owned, single-link, regular 0600 file")
        value = secret.read(4097).strip()
    if not re.fullmatch(rb"sk-[a-zA-Z0-9_-]{16,4093}", value):
        raise ValueError("Invalid OpenAI credential file")
    return value.decode("ascii")


def send(opener, key, body, *, timeout=120):
    request = Request(ENDPOINT, data=encode(body), headers={
        "Authorization": f"Bearer {key}", "Content-Type": "application/json",
    })
    try:
        with opener.open(request, timeout=timeout) as response:
            raw = response.read(MAX_PROVIDER_BYTES + 1)
    except HTTPError as error:
        status = f"http_{error.code}"
        with error:
            if error.code == 429:
                try:
                    body = json.loads(error.read(4096), object_pairs_hook=unique_members)
                    code = body["error"]["code"]
                    if isinstance(code, str) and code in QUOTA_ERRORS:
                        status = f"{status}_{code}"
                except (KeyError, TypeError, ValueError, OSError):
                    pass
        return status, None
    except (URLError, OSError):
        return "transport_error", None
    if len(raw) > MAX_PROVIDER_BYTES:
        return "response_too_large", None
    try:
        envelope = json.loads(raw, object_pairs_hook=unique_members)
    except (ValueError, UnicodeError):
        return "invalid_response", None
    if not isinstance(envelope, dict):
        return "invalid_response", None
    return "received", envelope


def output_text(envelope):
    output = envelope.get("output")
    if not isinstance(output, list):
        return []
    messages = (item["content"] for item in output if isinstance(item, dict)
                and item.get("type") == "message" and isinstance(item.get("content"), list))
    return [part["text"] for content in messages for part in content if isinstance(part, dict)
            and part.get("type") == "output_text" and isinstance(part.get("text"), str)]


def record(report, row):
    report.write(encode(row) + b"\n")
    report.flush()
    os.fsync(report.fileno())


def sync_report_directory(report_path):
    fd = os.open(report_path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def run(plan, bridge, key_path, report_path):
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    key = read_key(key_path)
    opener = build_opener(FixedEndpoint())
    models = defaultdict(lambda: dict(requests=0, accepted=0, estimated_micro_usd=0))
    with report_path.open("xb") as report:
        record(report, dict(event="plan", sha256=hashlib.sha256(encode(plan)).hexdigest(),
                            budget_micro_usd=plan["budget_micro_usd"], jobs=len(plan["jobs"])))
        sync_report_directory(report_path)
        for index, job in enumerate(plan["jobs"], 1):
            fixture = job["request"]
            model = fixture["model"]
            reserve = job["reserved_micro_usd"]
            meta = dict(index=index, case=job["case"], model=model, repetition=job["repetition"])
            record(report, dict(event="reserved", reserved_micro_usd=reserve, **meta))
            started = time.monotonic()
            status, envelope = send(opener, key, job["body"])
            elapsed_ms = round((time.monotonic() - started) * 1000)
            if envelope is None:
                record(report, dict(event="unknown", status=status, elapsed_ms=elapsed_ms,
                                    retained_micro_usd=reserve, **meta))
                print(f"Stopped after {status} on {model}. Reservation retained.", file=sys.stderr)
                return 1
            validation = production(bridge, [dict(fixture, op="response", envelope=envelope)])[0]
            actual = validation.get("actual_micro_usd")
            returned = envelope.get("model", "")
            known_model = returned == model or (isinstance(returned, str) and
                           re.fullmatch(re.escape(model) + r"-\d{4}-\d{2}-\d{2}", returned))
            if (not known_model or envelope.get("service_tier") != "default"
                    or type(actual) is not int or actual < 0):
                record(report, dict(event="unknown", status="unsettled_usage", elapsed_ms=elapsed_ms,
                                    retained_micro_usd=reserve, **meta))
                print(f"Stopped on unsettled usage for {model}. Reservation retained.", file=sys.stderr)
                return 1
            if actual > reserve:
                record(report, dict(event="over_reservation", estimated_micro_usd=actual,
                                    usage=envelope.get("usage"), elapsed_ms=elapsed_ms, **meta))
                print(f"Stopped after confirmed usage exceeded the reservation for {model}.", file=sys.stderr)
                return 1
            valid = validation["valid"]
            result = dict(event="result", valid=valid, estimated_micro_usd=actual,
                          usage=envelope.get("usage"), response_model=returned,
                          response_status=envelope.get("status"), elapsed_ms=elapsed_ms,
                          output=output_text(envelope), **meta)
            if type(validation.get("adapter_accepted")) is bool:
                result["adapter_accepted"] = validation["adapter_accepted"]
            record(report, result)
            models[model]["requests"] += 1
            models[model]["accepted"] += valid
            models[model]["estimated_micro_usd"] += actual
        record(report, dict(event="complete", models=models))
    print(json.dumps(models, indent=2))
    return 0


def budget_arg(value):
    try:
        amount = Decimal(value) * 1_000_000
        if not amount.is_finite() or not 0 < amount <= 200_000_000 or amount != int(amount):
            raise ValueError
    except (InvalidOperation, ValueError) as err:
        raise argparse.ArgumentTypeError("Specify a USD budget from 0.000001 to 200") from err
    return int(amount)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bridge", required=True, type=Path)
    parser.add_argument("--budget-usd", type=budget_arg, required=True)
    parser.add_argument("--campaign-budget-usd", type=budget_arg,
                        help="Cumulative cap for all live-*.jsonl runs in the report directory")
    parser.add_argument("--fixture-set", choices=FIXTURE_SETS, default="manual")
    parser.add_argument("--case", action="append", help="Select a fixture ID, repeatable. Default: all fixtures")
    parser.add_argument("--repetitions", type=int, default=1)
    parser.add_argument("--plan-out", type=Path, help="Write exact key-free plan to a new file")
    parser.add_argument("--live-plan-sha256", help="Run only when the rebuilt plan matches this digest")
    parser.add_argument("--key-file", type=Path)
    parser.add_argument("--report", type=Path, help="Write reservations and outcomes to a new JSONL file")
    opts = parser.parse_args()
    if not 1 <= opts.repetitions <= 20:
        parser.error("Use 1–20 repetitions")
    if bool(opts.live_plan_sha256) != bool(opts.key_file and opts.report):
        parser.error("Live mode needs a plan digest, key file and new report path")
    if not opts.live_plan_sha256 and (opts.key_file or opts.report):
        parser.error("Use key and report paths only with a live plan digest")
    if opts.campaign_budget_usd is not None and not opts.live_plan_sha256:
        parser.error("The campaign budget is checked at live admission")
    bridge = opts.bridge.resolve(strict=True)
    plan = build_plan(bridge, opts.case, opts.repetitions, opts.budget_usd, opts.fixture_set)
    payload = encode(plan)
    digest = hashlib.sha256(payload).hexdigest()
    if opts.plan_out:
        with opts.plan_out.open("xb") as plan_file:
            plan_file.write(payload)
    if opts.live_plan_sha256:
        if digest != opts.live_plan_sha256:
            parser.error("Plan digest differs from the rebuilt request set")
        if opts.campaign_budget_usd is not None:
            if not opts.report.name.startswith("live-") or opts.report.suffix != ".jsonl":
                parser.error("The campaign report must be named live-*.jsonl")
            with campaign_lock(opts.report.parent):
                totals = campaign_totals(opts.report.parent)
                accounted = totals["estimated_micro_usd"] + totals["retained_micro_usd"]
                if accounted + plan["reserved_micro_usd"] > opts.campaign_budget_usd:
                    parser.error("The batch's reservations exceed the remaining campaign budget")
                return run(plan, bridge, opts.key_file, opts.report)
        return run(plan, bridge, opts.key_file, opts.report)
    print(json.dumps(dict(plan_sha256=digest, requests=len(plan["jobs"]),
                          reserved_micro_usd=plan["reserved_micro_usd"], openai_requests=0)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
