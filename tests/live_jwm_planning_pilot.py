#!/usr/bin/env python3
"""Plan or run JWM Eva's synthetic, text-only Realtime corpus pilot.

Build the native test executable in the JWM checkout with
`cargo test --locked --offline -p jwm-eva --lib --no-run`. Pass that executable
with --binary to generate a key-free launch digest. Live mode writes both the
shared campaign receipt and the native corpus report and usage ledger.
Use --allow-usage-fix with a rebuilt binary and 16 explicit --case values to
plan a follow-up against the pinned JWM usage accounting patch.
Use --reconcile-report on a completed native run whose campaign receipt still
retains unknown usage. This mode uses existing local evidence only.
"""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import stat
import subprocess
from tempfile import TemporaryDirectory

from eva_quality_campaign_budget import campaign_lock, campaign_totals
from live_failure_quality import budget_arg, encode, record, sync_report_directory, unique_members


JWM = Path(__file__).resolve().parents[2] / "jwm"
AUDITED_REVISION = "3bffb3dc98a7a028fa3ba652237652aba7a1f808"
USAGE_FIX_PATHS = ("crates/jwm_eva_core/src/usage.rs", "eva/src/store.rs")
USAGE_FIX_DIFF_SHA256 = "7a7ad1b1d3cfc89a65f84add3d43dde7ab18b798ff8be68680dd56673684989c"
USAGE_FIX_CASE_COUNT = 16
GIT = ("git", "--no-optional-locks", "--no-replace-objects")
TEST_NAME = "session::corpus_runner::live_model_acceptance_corpus"
MODEL = "gpt-realtime-2.1-mini"
ENDPOINT = "wss://api.openai.com/v1/realtime"
PRICING = "openai-realtime-text-2026-12-11"
RATES = dict(input_text=600_000, cached_text=60_000, output_text=2_400_000,
             input_audio=10_000_000, cached_audio=300_000, output_audio=20_000_000)
CONTEXT_TOKENS = 128_000
OUTPUT_TOKENS = 4_096
ROUNDS = 8
NATIVE_RESERVE = 50_000
DEFAULT_CASES = ("eva-001", "eva-037", "eva-090", "eva-107", "eva-115", "eva-136", "eva-144", "eva-190")
MAX_EVIDENCE_BYTES = 4 * 1024 * 1024
PILOT_ATTEMPT = dict(index=1, case="jwm-realtime-planning-pilot", model=MODEL, repetition=1)


def micro_usd(weighted):
    return (weighted + 999_999) // 1_000_000


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def decode_json(raw):
    value = json.loads(raw, object_pairs_hook=unique_members)
    if not isinstance(value, dict):
        raise ValueError("Expected a JSON object in the JWM evidence")
    return value


def usage_fix_digest(source):
    status = subprocess.check_output([*GIT, "status", "--porcelain=v1", "-z", "--untracked-files=all",
                                      "--ignore-submodules=none", "--no-renames"], cwd=source)
    entries = status.split(b"\0")[:-1]
    if (len(entries) != len(USAGE_FIX_PATHS)
            or any(entry[:3] not in (b" M ", b"M  ", b"MM ") for entry in entries)
            or {entry[3:] for entry in entries} != {path.encode() for path in USAGE_FIX_PATHS}):
        raise ValueError("Usage-fix mode requires precisely the two audited tracked file modifications")
    diff = subprocess.check_output([*GIT, "diff", "--no-ext-diff", "--no-textconv", "--no-color",
                                    "--no-renames", "--binary", "--full-index", "--no-indent-heuristic",
                                    "--diff-algorithm=myers", "--unified=3", "--src-prefix=a/", "--dst-prefix=b/",
                                    "HEAD", "--", *USAGE_FIX_PATHS], cwd=source)
    digest = hashlib.sha256(diff).hexdigest()
    if digest != USAGE_FIX_DIFF_SHA256:
        raise ValueError("The tracked usage fix differs from the audited patch")
    return digest


def build_plan(source, binary, cases, budget, allow_usage_fix=False):
    revision = subprocess.check_output([*GIT, "rev-parse", "HEAD"], cwd=source, text=True).strip()
    if revision != AUDITED_REVISION:
        raise ValueError("The audited JWM revision is required")
    fix_digest = None
    if allow_usage_fix:
        fix_digest = usage_fix_digest(source)
        if binary is None or len(cases) != USAGE_FIX_CASE_COUNT:
            raise ValueError("Usage-fix mode requires a rebuilt binary and 16 explicit fixture IDs")
    else:
        modified = subprocess.check_output([*GIT, "status", "--porcelain", "--untracked-files=all", "--",
                                            "eva", "crates/jwm_eva_core", "crates/jwm_ipc_client",
                                            "crates/jwm_ipc_transport", "Cargo.toml", "Cargo.lock", ".cargo"],
                                           cwd=source)
        if modified:
            raise ValueError("A clean checkout of the audited JWM revision is required")
        if not 1 <= len(cases) <= len(DEFAULT_CASES):
            raise ValueError("Select 1–8 cases for the clean pilot")
    corpus_path = source / "eva/tests/corpus.json"
    corpus = corpus_path.read_bytes()
    available = {case["id"] for case in decode_json(corpus)["cases"]}
    if len(set(cases)) != len(cases) or not set(cases) <= available:
        raise ValueError("Select distinct cases from the JWM fixture corpus")
    if binary is not None and (not binary.is_file() or not os.access(binary, os.X_OK)):
        raise ValueError("The audited JWM test target must be a regular executable")
    binary_digest = sha256(binary) if binary is not None else None
    return pilot_plan(hashlib.sha256(corpus).hexdigest(), binary_digest, cases, budget, fix_digest)


def pilot_plan(corpus_digest, binary_digest, cases, budget, fix_digest=None):
    requests = len(cases) * ROUNDS
    per_request = micro_usd(CONTEXT_TOKENS * RATES["input_text"] + OUTPUT_TOKENS * RATES["output_text"])
    reserve = requests * per_request
    if reserve > budget:
        raise ValueError(f"The JWM pilot requires a reservation of {reserve} microUSD")
    plan = dict(schema="eva-jwm-realtime-planning-pilot/v1", revision=AUDITED_REVISION, model=MODEL,
                endpoint=ENDPOINT, corpus_sha256=corpus_digest, test=TEST_NAME,
                binary_sha256=binary_digest, cases=list(cases),
                pricing_version=PRICING, rates_micro_usd_per_mtok=RATES,
                max_input_tokens_per_response=CONTEXT_TOKENS, max_output_tokens_per_response=OUTPUT_TOKENS,
                max_responses_per_case=ROUNDS, max_responses=requests,
                reserved_micro_usd=reserve, reserved_per_response_micro_usd=per_request,
                campaign_budget_micro_usd=budget, audio_uploaded=False, desktop_execution=False)
    if fix_digest is not None:
        plan["usage_fix_diff_sha256"] = fix_digest
    return plan


def private_payload(stream):
    info = os.fstat(stream.fileno())
    if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1
            or stat.S_IMODE(info.st_mode) != 0o600 or info.st_size > MAX_EVIDENCE_BYTES):
        raise ValueError("JWM evidence must be an owned, private regular file")
    payload = stream.read(MAX_EVIDENCE_BYTES + 1)
    if len(payload) > MAX_EVIDENCE_BYTES:
        raise ValueError("JWM evidence exceeded its size limit")
    return payload


def private_file_bytes(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        return private_payload(stream)


def private_json(path):
    return decode_json(private_file_bytes(path))


def reconcile(native, usage, plan):
    manifest = native["manifest"]
    config = manifest["config"]
    if (manifest["model"] != MODEL or manifest["mode"] != "live_text_cold_plan_only"
            or any(manifest[field] is not False for field in ("execution_enabled", "microphone_enabled",
                                                              "real_desktop_access"))
            or config["openai"]["input_transcription"] is not False
            or config["openai"]["plan_max_output_tokens"] != OUTPUT_TOKENS
            or config["execution"]["max_planning_rounds"] != ROUNDS
            or config["pricing"]["version"] != PRICING
            or usage["summaries"] != {} or usage["archived_ids"] != []):
        raise ValueError("JWM manifest or fresh usage ledger differs from the approved pilot")

    cases = native["cases"]
    if set(cases) != set(plan["cases"]):
        raise ValueError("JWM did not record exactly the selected cases")
    ledger = usage["records"]
    known = set()
    total = 0
    counts = Counter()
    for case in cases.values():
        status = case["status"]
        records = case["cost_records"]
        if (status not in {"passed", "failed", "manual_review", "error", "blocked_fixture"}
                or status != case["grade"]["status"] or not isinstance(records, list)
                or len(records) > ROUNDS or len(records) != case["planning_responses"]):
            raise ValueError("JWM case evidence is incomplete")
        counts[status] += 1
        for receipt in records:
            response_id = receipt["response_or_request_id"]
            entry = ledger[response_id]
            if (response_id in known or not response_id.startswith("resp_")
                    or receipt["model"] != MODEL or entry["model"] != MODEL
                    or receipt["phase"] not in {"discovery", "plan", "schema_repair", "semantic_review"}
                    or receipt["phase"] != entry["phase"] or entry["price_version"] != PRICING
                    or receipt["unknown"] is not False or entry["unknown"] is not False
                    or receipt["reserved_microusd"] != NATIVE_RESERVE or entry["estimate_microusd"] != NATIVE_RESERVE
                    or entry["rates"] != RATES or entry["duration_seconds"] is not None):
                raise ValueError("JWM receipt did not settle one approved text response")
            tokens = entry["usage"]
            if (set(tokens) != set(RATES) or any(type(value) is not int or value < 0 for value in tokens.values())
                    or any(tokens[field] for field in ("input_audio", "cached_audio", "output_audio"))):
                raise ValueError("JWM receipt lacks valid text-only token usage")
            amount = micro_usd(sum(tokens[field] * rate for field, rate in RATES.items()))
            if (type(receipt["settled_microusd"]) is not int or type(entry["settled_microusd"]) is not int
                    or receipt["settled_microusd"] != amount or entry["settled_microusd"] != amount):
                raise ValueError("JWM report and ledger do not match independent pricing")
            known.add(response_id)
            total += amount
    summary = native["summary"]
    if (known != set(ledger) or len(known) > plan["max_responses"]
            or summary["cost_complete"] is not True or summary["cost_attribution_complete"] is not True
            or summary["unfinished_cost_case_ids"] != [] or summary["attributed_unknown_reserved_microusd"] != 0
            or summary["attributed_settled_local_estimate_microusd"] != total
            or summary["settled_local_estimate_microusd"] != total):
        raise ValueError("JWM case summaries and private billing ledger do not reconcile")
    return total, len(known), counts


def original_pilot(payload, evidence_name):
    rows = [decode_json(line) for line in payload.splitlines()]
    if not payload.endswith(b"\n") or [row.get("event") for row in rows] != ["plan", "reserved", "unknown"]:
        raise ValueError("Expected one JWM pilot reservation with a terminal unknown outcome")
    header, reservation, unknown = rows
    plan = header["pilot"]
    cases = plan["cases"]
    budget = header["budget_micro_usd"]
    digests = (plan["corpus_sha256"], plan["binary_sha256"])
    fix_digest = plan.get("usage_fix_diff_sha256")
    if (type(header["jobs"]) is not int or header["jobs"] != 1
            or type(budget) is not int or not 0 < budget <= 200_000_000
            or not isinstance(cases, list)
            or (fix_digest is None and not 1 <= len(cases) <= len(DEFAULT_CASES))
            or (fix_digest is not None and (fix_digest != USAGE_FIX_DIFF_SHA256 or len(cases) != USAGE_FIX_CASE_COUNT))
            or any(not isinstance(case, str) or not re.fullmatch(r"eva-\d{3}", case) for case in cases)
            or len(cases) != len(set(cases))
            or any(not isinstance(value, str) or not re.fullmatch(r"[a-f0-9]{64}", value) for value in digests)
            or header["sha256"] != hashlib.sha256(encode(plan)).hexdigest()
            or encode(plan) != encode(pilot_plan(*digests, cases, budget, fix_digest))):
        raise ValueError("The original JWM plan does not match the audited pilot")
    reserve = plan["reserved_micro_usd"]
    if (reservation != dict(event="reserved", reserved_micro_usd=reserve, **PILOT_ATTEMPT)
            or unknown != dict(event="unknown", status="unreconciled_jwm_usage", retained_micro_usd=reserve,
                               evidence_directory=evidence_name, **PILOT_ATTEMPT)
            or type(reservation["reserved_micro_usd"]) is not int or type(unknown["retained_micro_usd"]) is not int
            or any(type(row[field]) is not int for row in (reservation, unknown) for field in ("index", "repetition"))):
        raise ValueError("The original JWM unknown outcome does not match its reservation and evidence")
    return plan


def reconcile_report(report_path):
    if not report_path.name.startswith("live-") or report_path.suffix != ".jsonl":
        raise ValueError("Reconciliation requires a live-*.jsonl campaign report")
    evidence = report_path.with_suffix(".jwm")
    usage_dir = evidence / "state/jwm/eva"
    with campaign_lock(report_path.parent):
        for directory in (evidence, evidence / "state", usage_dir.parent, usage_dir):
            info = directory.lstat()
            if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700:
                raise ValueError("JWM evidence directories must be owned and have mode 0700")
        fd = os.open(report_path, os.O_RDWR | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "a+b") as report:
            report.seek(0)
            original = private_payload(report)
            plan = original_pilot(original, evidence.name)
            native = private_file_bytes(evidence / "native-corpus.json")
            usage = private_file_bytes(usage_dir / "usage.json")
            actual, requests, counts = reconcile(decode_json(native), decode_json(usage), plan)
            hashes = dict(original_report=hashlib.sha256(original).hexdigest(),
                          native_corpus=hashlib.sha256(native).hexdigest(),
                          native_usage=hashlib.sha256(usage).hexdigest())
            results = dict(estimated_micro_usd=actual, provider_responses=requests, case_counts=counts,
                           evidence_directory=evidence.name, evidence_sha256=hashes)
            record(report, dict(event="reconciled", **results, **PILOT_ATTEMPT))
    print(json.dumps(results))
    return int(actual > plan["reserved_micro_usd"])


def native_config(key_file, reserve):
    price_lines = "\n".join(f"{field} = {rate / 1_000_000:.6f}" for field, rate in RATES.items())
    return (f'[openai]\nmodel = "{MODEL}"\ntransport = "websocket"\napi_key_source = "file"\n'
            f'api_key_file = {json.dumps(str(key_file), ensure_ascii=False)}\n'
            f'input_transcription = false\nplan_max_output_tokens = {OUTPUT_TOKENS}\nkeep_warm = false\n'
            f'[execution]\nmax_planning_rounds = {ROUNDS}\n'
            '[turn_detection]\ncreate_response = false\ninterrupt_response = false\n'
            '[wake_word]\nenabled = false\n[applications]\n'
            f'[budget]\nenabled = true\ndaily_limit_usd = {reserve / 1_000_000:.6f}\ntimezone = "UTC"\n'
            f'[pricing]\nmodel = "{MODEL}"\nversion = "{PRICING}"\n{price_lines}\n')


def run_native(candidate, evidence, plan, key_file):
    # The Rust fixture appends its own directory and socket name to TMPDIR.
    # Keep that path within the Unix socket limit even for long report paths.
    with TemporaryDirectory(prefix="eva-jwm-", dir="/tmp") as temporary:
        private = Path(temporary)
        for directory in ("config/jwm", "runtime", "tmp"):
            (private / directory).mkdir(parents=True, mode=0o700)
        (private / "config/jwm/eva.toml").write_text(native_config(key_file, plan["reserved_micro_usd"]),
                                                     encoding="utf-8")
        env = dict(PATH=os.defpath, TZ="UTC", XDG_CONFIG_HOME=str(private / "config"),
                   XDG_RUNTIME_DIR=str(private / "runtime"), XDG_STATE_HOME=str(evidence / "state"),
                   TMPDIR=str(private / "tmp"), JWM_EVA_RUN_LIVE_CORPUS="1",
                   JWM_EVA_CORPUS_OUTPUT=str(evidence / "native-corpus.json"),
                   JWM_EVA_CORPUS_CASES=",".join(plan["cases"]), JWM_EVA_CORPUS_LIMIT=str(len(plan["cases"])))
        with (evidence / "native.log").open("xb") as log:
            with subprocess.Popen([candidate, "--ignored", "--exact", TEST_NAME, "--nocapture"],
                                  env=env, cwd=evidence, start_new_session=True,
                                  stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT) as child:
                try:
                    return child.wait(timeout=30 + 60 * len(plan["cases"]))
                except BaseException:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    raise


def run(plan, digest, binary, key_file, report_path):
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    info = key_file.lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1
            or stat.S_IMODE(info.st_mode) != 0o600):
        raise ValueError("The native credential reference must name an owned, single-link, regular mode-0600 file")
    reserve = plan["reserved_micro_usd"]
    budget = plan["campaign_budget_micro_usd"]
    with campaign_lock(report_path.parent):
        totals = campaign_totals(report_path.parent)
        if totals["estimated_micro_usd"] + totals["retained_micro_usd"] + reserve > budget:
            raise ValueError("The JWM pilot exceeds the remaining quality campaign budget")
        evidence = report_path.with_suffix(".jwm")
        evidence.mkdir(mode=0o700)
        with TemporaryDirectory(prefix="jwm-candidate-", dir=evidence) as temporary:
            candidate = Path(temporary) / "jwm-eva-test"
            shutil.copyfile(binary, candidate)
            candidate.chmod(0o700)
            if sha256(candidate) != plan["binary_sha256"]:
                raise ValueError("The copied JWM test executable differs from the approved plan")
            with report_path.open("xb") as report:
                record(report, dict(event="plan", sha256=digest, jobs=1, budget_micro_usd=budget, pilot=plan))
                sync_report_directory(report_path)
                record(report, dict(event="reserved", reserved_micro_usd=reserve, **PILOT_ATTEMPT))
                try:
                    code = run_native(candidate, evidence, plan, key_file)
                    if code:
                        raise ValueError(f"JWM corpus test exited with status {code}")
                    actual, requests, counts = reconcile(private_json(evidence / "native-corpus.json"),
                                                          private_json(evidence / "state/jwm/eva/usage.json"), plan)
                except (AttributeError, KeyError, OSError, TypeError, ValueError, subprocess.TimeoutExpired) as error:
                    record(report, dict(event="unknown", status="unreconciled_jwm_usage", retained_micro_usd=reserve,
                                        evidence_directory=evidence.name, **PILOT_ATTEMPT))
                    raise ValueError(f"JWM pilot accounting remains unresolved ({error})") from error
                results = dict(estimated_micro_usd=actual, provider_responses=requests, case_counts=counts,
                               evidence_directory=evidence.name)
                if actual > reserve:
                    record(report, dict(event="over_reservation", **results, **PILOT_ATTEMPT))
                    raise ValueError("JWM usage exceeded the full pilot reservation")
                record(report, dict(event="result", **results, **PILOT_ATTEMPT))
                record(report, dict(event="complete", **results))
    print(json.dumps(results))
    return int(not requests or bool(counts["error"] or counts["blocked_fixture"]))


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jwm-source", type=Path, default=JWM)
    parser.add_argument("--binary", type=Path, help="JWM's audited native test executable")
    parser.add_argument("--campaign-budget-usd", type=budget_arg)
    parser.add_argument("--case", action="append", help="Repeatable fixture ID, up to eight in the clean pilot")
    parser.add_argument("--allow-usage-fix", action="store_true",
                        help="Pin the audited native usage fix and require 16 explicit fixture IDs")
    parser.add_argument("--live-plan-sha256", help="Explicitly run the identical approved plan")
    parser.add_argument("--key-file", type=Path, help="Absolute path to the existing native credential file")
    parser.add_argument("--report", type=Path, help="New live-*.jsonl file in the shared campaign directory")
    parser.add_argument("--reconcile-report", type=Path, help="Append a settlement to an existing unknown JWM report")
    args = parser.parse_args()
    if args.reconcile_report:
        if any((args.binary, args.campaign_budget_usd, args.case, args.allow_usage_fix,
                args.live_plan_sha256, args.key_file, args.report)):
            parser.error("Use --reconcile-report by itself to verify existing local evidence")
        try:
            return reconcile_report(args.reconcile_report.absolute())
        except (AttributeError, KeyError, OSError, TypeError, ValueError) as error:
            parser.error(str(error))
    if args.campaign_budget_usd is None:
        parser.error("--campaign-budget-usd is required to plan or run the pilot")
    if args.live_plan_sha256:
        if not (args.binary and args.key_file and args.key_file.is_absolute() and args.report
                and args.report.name.startswith("live-") and args.report.suffix == ".jsonl"):
            parser.error("Live mode needs a native binary, absolute key-file reference, and new live-*.jsonl report")
    elif args.key_file or args.report:
        parser.error("Key and report paths apply only to the approved live plan")
    try:
        binary = args.binary.resolve(strict=True) if args.binary is not None else None
        plan = build_plan(args.jwm_source, binary, args.case or DEFAULT_CASES, args.campaign_budget_usd,
                          args.allow_usage_fix)
        digest = hashlib.sha256(encode(plan)).hexdigest()
        if args.live_plan_sha256:
            if digest != args.live_plan_sha256:
                parser.error("The rebuilt native pilot plan differs from the approved digest")
            return run(plan, digest, binary, args.key_file, args.report.absolute())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))
    print(json.dumps(dict(plan_sha256=digest, live_ready=binary is not None, openai_requests=0, plan=plan), indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
