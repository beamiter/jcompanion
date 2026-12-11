#!/usr/bin/env python3
"""Evaluate pinned Eva Decision V2 cases through the production Responses adapter."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from eva_quality_campaign_budget import campaign_lock, campaign_totals
from live_failure_quality import ENDPOINT, PROFILES, budget_arg, encode, production, run


def build_plan(bridge, selected, models, budget):
    commands = [dict(op="plan", model=model) for model in models] if models else [dict(op="plan")]
    job_sets = production(bridge, commands)
    jobs = []
    seen = set()
    for entry in job_sets:
        for fixture in entry["jobs"]:
            case = fixture["id"]
            model = fixture["model"]
            if selected and case not in selected:
                continue
            body = fixture["body"]
            reserve = fixture["reserved_micro_usd"]
            if ((case, model) in seen or fixture["max_provider_calls"] != 1
                    or model not in {profile[0] for profile in PROFILES}
                    or body.get("model") != model or body.get("service_tier") != "default"
                    or body.get("store") is not False or body.get("stream") is not False
                    or body.get("prompt_cache_options") != {"mode": "explicit"}
                    or any(field in body for field in ("tools", "background", "previous_response_id"))
                    or type(reserve) is not int or reserve <= 0):
                raise ValueError("Unexpected synthetic Decision V2 request")
            seen.add((case, model))
            jobs.append(dict(case=case, role=fixture["role"], repetition=1, body=body,
                             reserved_micro_usd=reserve, request=dict(id=case, model=model)))
    if not jobs or set(selected) - {case for case, _ in seen}:
        raise ValueError("Selected cases must be present in the fixed bridge suite")
    reserve = sum(job["reserved_micro_usd"] for job in jobs)
    if reserve > budget:
        raise ValueError(f"Decision suite reserves {reserve} microUSD, over its batch cap {budget}")
    return dict(schema="eva-decision-quality/v1", endpoint=ENDPOINT,
                bridge_sha256=hashlib.sha256(bridge.read_bytes()).hexdigest(),
                runners_sha256={name: hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()
                                for name in (Path(__file__).name, "live_failure_quality.py",
                                             "eva_quality_campaign_budget.py")},
                budget_micro_usd=budget, reserved_micro_usd=reserve, jobs=jobs)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bridge", type=Path, required=True)
    parser.add_argument("--budget-usd", type=budget_arg, required=True)
    parser.add_argument("--campaign-budget-usd", type=budget_arg)
    parser.add_argument("--case", action="append", default=[], help="Select fixed case IDs")
    parser.add_argument("--model", action="append", default=[], choices=[profile[0] for profile in PROFILES],
                        help="Compare models on the same cases. Default: configured role per case")
    parser.add_argument("--plan-out", type=Path)
    parser.add_argument("--live-plan-sha256")
    parser.add_argument("--key-file", type=Path)
    parser.add_argument("--report", type=Path)
    opts = parser.parse_args()
    if len(set(opts.case)) != len(opts.case) or len(set(opts.model)) != len(opts.model):
        parser.error("Select distinct cases and models")
    if opts.live_plan_sha256:
        if not (opts.key_file and opts.campaign_budget_usd and opts.report
                and opts.report.name.startswith("live-") and opts.report.suffix == ".jsonl"):
            parser.error("Live mode requires a campaign budget, key file and a new live-*.jsonl report")
    elif opts.key_file or opts.report:
        parser.error("Key and report paths are only used in live mode")
    try:
        bridge = opts.bridge.resolve(strict=True)
        plan = build_plan(bridge, opts.case, opts.model, opts.budget_usd)
        payload = encode(plan)
        digest = hashlib.sha256(payload).hexdigest()
        if opts.plan_out:
            with opts.plan_out.open("xb") as out:
                out.write(payload)
        if not opts.live_plan_sha256:
            print(json.dumps(dict(plan_sha256=digest, requests=len(plan["jobs"]),
                                  reserved_micro_usd=plan["reserved_micro_usd"], openai_requests=0)))
            return 0
        if opts.live_plan_sha256 != digest:
            parser.error("Plan digest differs from the rebuilt request set")
        with campaign_lock(opts.report.parent):
            totals = campaign_totals(opts.report.parent)
            exposure = totals["estimated_micro_usd"] + totals["retained_micro_usd"]
            if exposure + plan["reserved_micro_usd"] > opts.campaign_budget_usd:
                raise ValueError("The Decision V2 batch exceeds the remaining campaign budget")
            return run(plan, bridge, opts.key_file, opts.report)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
