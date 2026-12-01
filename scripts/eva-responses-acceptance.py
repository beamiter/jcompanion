#!/usr/bin/env python3
"""Prepare, inspect, and explicitly approve a synthetic Responses acceptance run.

prepare/verify never read a credential or request network access. The live
subcommand requires the SHA-256 of a previously inspected manifest, consumes it
once, then reads a key into a sealed anonymous memfd. No key file is created.
"""

import argparse
import contextlib
import fcntl
import getpass
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import resource
import select
import signal
import stat
import subprocess
import tempfile
import time
import uuid
import warnings


SCHEMA = "eva-responses-acceptance/v1"
PLAN_SCHEMA = "eva-responses-fixture-plan/v1"
ENDPOINT = "https://api.openai.com/v1/responses"
MODEL = "gpt-6-luna"
DEFAULT_BUDGET = 30_000
MAX_BUDGET = 30_000
MAX_OUTPUT_TOKENS = 384
PLAN_LIFETIME_SECONDS = 24 * 60 * 60
MAX_FILE_BYTES = 1_048_576
HEX = re.compile(r"[0-9a-f]{64}")
SAFE_ID = re.compile(r"[A-Za-z0-9_.-]{1,128}")
TYPED_ERROR = re.compile(r"jcompaniond fail-closed: ([a-zA-Z][a-zA-Z0-9_]{0,79})")
FIXTURES = (("text", 1), ("grounded", 1), ("tools", 4))
PRICE = {"input_micro_usd_per_mtok": 100_000,
         "output_micro_usd_per_mtok": 500_000,
         "cache": {"read_micro_usd_per_mtok": 10_000,
                   "write_30m_micro_usd_per_mtok": 125_000,
                   "write_12h_micro_usd_per_mtok": 250_000}}
TOKEN_FIELDS = ("input_tokens", "output_tokens", "total_tokens", "cache_read_tokens",
                "cache_write_30m_tokens", "cache_write_12h_tokens")
# Some portable CPython builds omit these Linux constants despite exposing
# memfd_create. The kernel still checks the exact sealing operations.
F_ADD_SEALS = getattr(fcntl, "F_ADD_SEALS", 1033)
F_GET_SEALS = getattr(fcntl, "F_GET_SEALS", 1034)
SEALS = (getattr(fcntl, "F_SEAL_SEAL", 1) | getattr(fcntl, "F_SEAL_SHRINK", 2)
         | getattr(fcntl, "F_SEAL_GROW", 4) | getattr(fcntl, "F_SEAL_WRITE", 8))
NETWORK_ENV = ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy",
               "https_proxy", "all_proxy", "no_proxy", "SSL_CERT_FILE", "SSL_CERT_DIR",
               "CURL_CA_BUNDLE")
PROXY_ENV = {key for key in NETWORK_ENV if key.lower() in ("http_proxy", "https_proxy", "all_proxy")}
PROXY_POLICIES = ("exact", "managed-loopback")
LOOPBACK_PROXY = re.compile(r"(?P<scheme>http|https|socks5|socks5h)://(?P<host>\[[0-9A-Fa-f:.]+\]|[0-9.]+):(?P<port>[0-9]{1,5})")
DISCLOSURE = {
    "data": "Only fixed fictional task, memory, and goal fixtures; no existing profile or user data.",
    "approval": "This exact manifest authorizes one execution in its original directory, at most six POSTs, with no retries. Deleting or rewriting local approval state is outside this guard's trust boundary.",
    "continuations": "Later tool bodies contain the model's bounded carried items and fixed local fixture outputs.",
    "credentials": "Read only after approval; sealed anonymous memfd; never argv, environment, or a key file.",
    "cost": "Local reservation limit using current Standard prices and request-byte token bounds plus margin; not an OpenAI account billing limit.",
    "unknown_billing": "Missing or unusable usage retains the full reservation; an incomplete or failed answer may still have usable billed usage. No automatic retry.",
    "transport": "The existing proxy and TLS policy is retained. Exact is the default; explicit managed-loopback policy allows only port changes on existing credential-free literal-loopback proxy URLs between prepare and live. Scheme, host, variable presence, NO_PROXY, and CA settings/content remain bound. The full actual policy is frozen within live. Proxy URLs and certificate paths are not written into the manifest or report.",
    "invoice": "Usage reconciliation is not invoice verification. Compare returned response IDs, UTC times, model, and totals with your project usage/billing separately.",
    "storage": "store:false; provider retention policy still applies. No raw provider text is saved by this runner.",
    "excluded": "No cancellation probe, account discovery, input-token-count endpoint, native UI, audio, real memory write, or agent task execution.",
}


class Rejected(Exception):
    """Only fixed labels may leave the runner's error boundary."""


def require(condition, label):
    if not condition:
        raise Rejected(label)


def integer(value, minimum=0, maximum=2**63 - 1):
    return type(value) is int and minimum <= value <= maximum


def canonical(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=False, indent=2, allow_nan=False) + "\n").encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def strict_json(data):
    def pairs(items):
        result = {}
        for key, value in items:
            require(key not in result, "duplicate_json_member")
            result[key] = value
        return result
    return json.loads(data, object_pairs_hook=pairs,
                      parse_constant=lambda _: (_ for _ in ()).throw(Rejected("invalid_json_number")))


def private_directory(path):
    meta = path.lstat()
    require(stat.S_ISDIR(meta.st_mode) and meta.st_uid == os.geteuid()
            and not meta.st_mode & 0o077, "directory_not_private")


def private_read(path, limit=MAX_FILE_BYTES):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        meta = os.fstat(stream.fileno())
        require(stat.S_ISREG(meta.st_mode) and meta.st_uid == os.geteuid()
                and not meta.st_mode & 0o077, "file_not_private")
        data = stream.read(limit + 1)
        require(len(data) <= limit, "file_too_large")
        return data


def fsync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_new(path, data, mode=0o600):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode), "wb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    fsync_directory(path.parent)


def replace_private(path, data):
    temporary = path.with_name(".next-" + uuid.uuid4().hex)
    try:
        write_new(temporary, data)
        os.replace(temporary, path)
        fsync_directory(path.parent)
    finally:
        temporary.unlink(missing_ok=True)


def copy_binary(source, destination, expected=None):
    hasher = hashlib.sha256()
    with source.open("rb") as incoming, os.fdopen(os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o700), "wb") as output:
        require(stat.S_ISREG(os.fstat(incoming.fileno()).st_mode), "binary_not_regular")
        for block in iter(lambda: incoming.read(1_048_576), b""):
            hasher.update(block)
            output.write(block)
        output.flush()
        os.fsync(output.fileno())
    destination.chmod(0o500)
    actual = hasher.hexdigest()
    require(expected is None or actual == expected, "binary_changed")
    return actual


def clean_environment(profile, network_environment=None):
    # Proxy and CA policy belongs to the execution environment. No account,
    # session-bus, debug-transport, loader, or credential variables are inherited.
    source = os.environ if network_environment is None else network_environment
    env = {key: source[key] for key in NETWORK_ENV if key in source}
    env.update(PATH="/usr/bin:/bin", LANG="C.UTF-8", LC_ALL="C.UTF-8", HOME=str(profile),
               XDG_CONFIG_HOME=str(profile / "config"), XDG_STATE_HOME=str(profile / "state"),
               XDG_CACHE_HOME=str(profile / "cache"), XDG_RUNTIME_DIR=str(profile))
    return env


def network_policy_snapshot(proxy_policy="exact"):
    require(proxy_policy in PROXY_POLICIES, "invalid_proxy_policy")
    values = {key: os.environ[key] for key in NETWORK_ENV if key in os.environ}
    approved_values = dict(values)
    if proxy_policy == "managed-loopback":
        for key in PROXY_ENV & values.keys():
            value = values[key]
            match = LOOPBACK_PROXY.fullmatch(value)
            require(match is not None, "managed_proxy_url_unsupported")
            host, port = match["host"], int(match["port"])
            try:
                loopback = ipaddress.ip_address(host[1:-1] if host.startswith("[") else host).is_loopback
            except ValueError:
                loopback = False
            require(loopback and 1 <= port <= 65535, "managed_proxy_url_unsupported")
            # Preserve every byte except the final port digits. No URL parser
            # may lowercase hosts/schemes or silently strip control characters.
            approved_values[key] = value[:match.start("port")] + "<runtime-port>"
    trust = {}
    # Bind both configured file names and their contents without disclosing
    # paths or proxy authentication values in the approval artifact.
    files = {Path("/etc/ssl/certs/ca-certificates.crt")}
    for key in ("SSL_CERT_FILE", "CURL_CA_BUNDLE"):
        if values.get(key):
            files.add(Path(values[key]))
    if values.get("SSL_CERT_DIR"):
        for directory in values["SSL_CERT_DIR"].split(":"):
            for index, entry in enumerate(Path(directory).iterdir()):
                require(index < 2048, "tls_policy_directory_too_large")
                if entry.is_file():
                    files.add(entry)
    for path in sorted(files):
        # A misconfigured FIFO must not suspend a key-free offline check.
        # CA bundle symlinks remain supported; reject its target before reading.
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC), "rb") as stream:
            require(stat.S_ISREG(os.fstat(stream.fileno()).st_mode), "tls_policy_not_regular")
            content = stream.read(8 * MAX_FILE_BYTES + 1)
            require(len(content) <= 8 * MAX_FILE_BYTES, "tls_policy_file_too_large")
        trust[str(path)] = digest(content)
    # Both hashes use the same captured values and certificate contents. The
    # raw environment stays in memory for dispatch and is never serialized.
    return dict(environment=values,
                exact_sha256=digest(canonical(dict(environment=values, trust_files=trust))),
                approved_sha256=digest(canonical(dict(environment=approved_values, trust_files=trust))))


def network_policy_digest():
    return network_policy_snapshot()["exact_sha256"]


def config_for(fixture, budget, timeout_ms):
    count = dict(FIXTURES)[fixture]
    return dict(enabled=True, provider="openai_responses", endpoint=ENDPOINT, model=MODEL,
                structured_outputs=fixture != "text", decision="v1" if fixture == "text" else "v2",
                reasoning_effort="none", max_output_tokens=MAX_OUTPUT_TOKENS,
                timeout_ms=timeout_ms, max_requests_per_session=count,
                daily_budget_usd=budget / 1_000_000, monthly_budget_usd=budget / 1_000_000,
                proactivity="quiet", tools=fixture == "tools", stream=fixture == "grounded",
                disable_prompt_cache=True, credential={"source": "fd", "fd": 3})


def invoke(binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
    replace_private(profile / "provider.json", canonical(config))
    command = [str(binary), "--provider-check", str(profile), "--live" if live else "--plan",
               "--acceptance-fixture", fixture]
    with subprocess.Popen(command, env=clean_environment(profile, network_environment), stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
                          pass_fds=(() if credential_fd is None else (credential_fd,))) as process:
        try:
            output, diagnostics = process.communicate(
                timeout=config["timeout_ms"] * config["max_requests_per_session"] / 1000 + 6)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.communicate()
            raise Rejected("interrupted_or_probe_timeout") from None
    require(len(output) <= MAX_FILE_BYTES and len(diagnostics) <= 8192, "probe_output_too_large")
    typed = TYPED_ERROR.fullmatch(diagnostics.decode("utf-8", errors="replace").strip())
    error = typed[1] if typed else ("unclassified_probe_failure" if process.returncode else None)
    events = [strict_json(line) for line in output.splitlines() if line]
    require(all(type(event) is dict for event in events), "invalid_probe_output")
    return events, error, process.returncode


def cost(tokens, rate):
    return (tokens * rate + 999_999) // 1_000_000


def reserve(input_upper, output_limit, price=PRICE):
    rate = max(price["input_micro_usd_per_mtok"], *price["cache"].values())
    return cost(input_upper, rate) + max(0, min(input_upper, 4) - 1) + cost(output_limit, price["output_micro_usd_per_mtok"])


def checked_plan(event, fixture, budget):
    require(type(event) is dict and event.get("check") == "plan" and event.get("schema") == PLAN_SCHEMA
            and event.get("fixture") == fixture and event.get("model") == MODEL, "invalid_fixture_plan")
    require(event.get("price") == PRICE, "price_changed")
    require(event.get("max_requests") == dict(FIXTURES)[fixture]
            and event.get("max_cumulative_reservation_micro_usd") == budget
            and event.get("max_output_tokens") == MAX_OUTPUT_TOKENS, "plan_bounds_changed")
    body = event["initial_request"]
    require(type(body) is dict, "invalid_request_object")
    wire = json.dumps(body, sort_keys=True, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()
    require(event.get("initial_request_sha256") == digest(wire)
            and event.get("initial_request_bytes") == len(wire), "request_bytes_changed")
    require(body.get("model") == MODEL and body.get("store") is False
            and body.get("service_tier") == "default" and body.get("max_output_tokens") == MAX_OUTPUT_TOKENS,
            "unsafe_request_policy")
    require(integer(event.get("max_request_bytes"), len(wire), 16_384)
            and integer(event.get("input_margin_tokens"), 2048, 2048), "unsafe_input_bound")
    require(event.get("initial_reserved_micro_usd") == reserve(len(wire) + event["input_margin_tokens"], MAX_OUTPUT_TOKENS)
            and event.get("per_request_upper_micro_usd") == reserve(event["max_request_bytes"] + event["input_margin_tokens"], MAX_OUTPUT_TOKENS),
            "plan_reservation_mismatch")
    return event


def plans(binary, directory, budget, timeout_ms):
    rows = []
    for fixture, _ in FIXTURES:
        profile = directory / fixture
        profile.mkdir(mode=0o700)
        config = config_for(fixture, budget, timeout_ms)
        events, error, status = invoke(binary, profile, config, fixture)
        require(status == 0 and error is None and len(events) == 1, "offline_plan_failed")
        rows.append(dict(name=fixture, config=config, plan=checked_plan(events[0], fixture, budget)))
        require(not (profile / "usage-ledger.json").exists(), "plan_created_usage_ledger")
    return rows


def prepare(binary, directory, budget=DEFAULT_BUDGET, timeout_ms=20_000, proxy_policy="exact"):
    require(integer(budget, 1, MAX_BUDGET) and integer(timeout_ms, 1000, 25_000), "invalid_bounds")
    require(proxy_policy in PROXY_POLICIES, "invalid_proxy_policy")
    directory.mkdir(mode=0o700)
    private_directory(directory)
    copied = directory / "jcompaniond"
    binary_hash = copy_binary(binary.resolve(strict=True), copied)
    with tempfile.TemporaryDirectory(prefix="eva-responses-plan-") as temporary:
        fixtures = plans(copied.resolve(), Path(temporary), budget, timeout_ms)
    now = int(time.time())
    network = network_policy_snapshot(proxy_policy)
    worst = sum(row["plan"]["per_request_upper_micro_usd"] * dict(FIXTURES)[row["name"]] for row in fixtures)
    manifest = dict(schema=SCHEMA, run_id=uuid.uuid4().hex, created_at_unix=now,
                    expires_at_unix=now + PLAN_LIFETIME_SECONDS, runner_sha256=digest(Path(__file__).read_bytes()),
                    binary_sha256=binary_hash, model=MODEL, endpoint=ENDPOINT,
                    plan_directory=str(directory.resolve()), proxy_policy=proxy_policy,
                    network_policy_sha256=network["approved_sha256"],
                    prepared_network_exact_sha256=network["exact_sha256"],
                    budget_micro_usd=budget, max_requests=sum(n for _, n in FIXTURES),
                    timeout_ms=timeout_ms, fixtures=fixtures, disclosure=DISCLOSURE,
                    bounded_maximum_reservation_micro_usd=worst,
                    full_worst_case_fits_budget=worst <= budget)
    encoded = canonical(manifest)
    write_new(directory / "manifest.json", encoded)
    return dict(status="prepared_offline", manifest_sha256=digest(encoded), budget_micro_usd=budget,
                proxy_policy=proxy_policy,
                max_requests=manifest["max_requests"], bounded_maximum_reservation_micro_usd=worst,
                full_worst_case_fits_budget=worst <= budget, live_requests=0)


def load_manifest(directory, approved=None, *, with_network_snapshot=False):
    private_directory(directory)
    encoded = private_read(directory / "manifest.json")
    actual = digest(encoded)
    require(approved is None or (isinstance(approved, str) and HEX.fullmatch(approved) and approved == actual),
            "approval_missing_or_mismatched")
    manifest = strict_json(encoded)
    require(type(manifest) is dict and manifest.get("schema") == SCHEMA, "invalid_manifest")
    require(manifest.get("runner_sha256") == digest(Path(__file__).read_bytes()), "runner_changed")
    require(manifest.get("plan_directory") == str(directory.resolve()), "plan_directory_changed")
    network = network_policy_snapshot(manifest.get("proxy_policy", "exact"))
    require(manifest.get("network_policy_sha256") == network["approved_sha256"], "network_policy_changed")
    prepared_exact = manifest.get("prepared_network_exact_sha256", manifest.get("network_policy_sha256"))
    require(isinstance(prepared_exact, str) and HEX.fullmatch(prepared_exact), "invalid_network_policy_hash")
    require(manifest.get("proxy_policy", "exact") != "exact"
            or prepared_exact == manifest["network_policy_sha256"], "invalid_network_policy_hash")
    require(manifest.get("model") == MODEL and manifest.get("endpoint") == ENDPOINT
            and manifest.get("disclosure") == DISCLOSURE and manifest.get("max_requests") == 6,
            "manifest_policy_changed")
    now = int(time.time())
    created, expires = manifest.get("created_at_unix"), manifest.get("expires_at_unix")
    require(integer(created, 0, now + 60) and integer(expires)
            and expires == created + PLAN_LIFETIME_SECONDS and now <= expires, "manifest_expired")
    require(isinstance(manifest.get("run_id"), str) and re.fullmatch(r"[0-9a-f]{32}", manifest["run_id"]), "invalid_run_id")
    budget, timeout_ms = manifest.get("budget_micro_usd"), manifest.get("timeout_ms")
    require(integer(budget, 1, MAX_BUDGET) and integer(timeout_ms, 1000, 25_000), "invalid_bounds")
    require(isinstance(manifest.get("binary_sha256"), str) and HEX.fullmatch(manifest["binary_sha256"]), "invalid_binary_hash")
    require(type(manifest.get("fixtures")) is list and len(manifest["fixtures"]) == len(FIXTURES), "fixture_list_changed")
    for row, (fixture, _) in zip(manifest["fixtures"], FIXTURES):
        require(type(row) is dict and set(row) == {"name", "config", "plan"} and row["name"] == fixture
                and row["config"] == config_for(fixture, budget, timeout_ms), "fixture_config_changed")
        checked_plan(row["plan"], fixture, budget)
    worst = sum(row["plan"]["per_request_upper_micro_usd"] * dict(FIXTURES)[row["name"]] for row in manifest["fixtures"])
    require(manifest.get("bounded_maximum_reservation_micro_usd") == worst
            and manifest.get("full_worst_case_fits_budget") is (worst <= budget), "budget_summary_changed")
    return (manifest, actual, network) if with_network_snapshot else (manifest, actual)


@contextlib.contextmanager
def verified_copy(directory, manifest):
    # Take one immutable private snapshot before inspecting or reading a key.
    private_read(directory / "jcompaniond", limit=512 * 1024 * 1024)
    with tempfile.TemporaryDirectory(prefix="eva-responses-run-") as temporary:
        root = Path(temporary)
        copied = root / "jcompaniond"
        copy_binary(directory / "jcompaniond", copied, manifest["binary_sha256"])
        planned = root / "verify"
        planned.mkdir(mode=0o700)
        observed = plans(copied, planned, manifest["budget_micro_usd"], manifest["timeout_ms"])
        require(observed == manifest["fixtures"], "daemon_plan_changed")
        yield copied, root


def verify(directory):
    manifest, actual = load_manifest(directory)
    with verified_copy(directory, manifest):
        pass
    return dict(status="verified_offline", manifest_sha256=actual, live_requests=0,
                approval_consumed=(directory / "approval-used.json").exists())


def consume_approval(directory, manifest_hash, run_id):
    write_new(directory / "approval-used.json", canonical(dict(
        schema="eva-responses-approval-use/v1", manifest_sha256=manifest_hash,
        run_id=run_id, consumed_at_unix=int(time.time()), replay_allowed=False)))


def check_credential_channel(credential_fd):
    if credential_fd is not None:
        require(integer(credential_fd, 0, 2**31 - 1), "invalid_credential_fd")
        try:
            flags = fcntl.fcntl(credential_fd, fcntl.F_GETFL)
        except OSError as error:
            raise Rejected("invalid_credential_fd") from error
        require(flags & os.O_ACCMODE != os.O_WRONLY, "invalid_credential_fd")
        return
    try:
        with open("/dev/tty", "r+") as terminal:
            require(terminal.isatty(), "credential_tty_required")
    except OSError as error:
        raise Rejected("credential_tty_required") from error


def read_key(credential_fd=None):
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    if credential_fd is None:
        # getpass can otherwise silently fall back to an echoed stdin stream.
        with open("/dev/tty", "r+") as terminal:
            require(terminal.isatty(), "credential_tty_required")
            with warnings.catch_warnings():
                warnings.simplefilter("error", getpass.GetPassWarning)
                secret = bytearray(getpass.getpass("OpenAI API key (hidden; memory only): ", stream=terminal).encode("ascii"))
    else:
        require(integer(credential_fd, 0, 2**31 - 1), "invalid_credential_fd")
        secret = bytearray()
        deadline = time.monotonic() + 5
        while len(secret) <= 4096:
            remaining = deadline - time.monotonic()
            require(remaining > 0 and select.select([credential_fd], [], [], remaining)[0], "credential_read_timeout")
            chunk = os.read(credential_fd, 4097 - len(secret))
            if not chunk:
                break
            secret.extend(chunk)
            if len(secret) > 4096:
                break
    # A final line ending is conventional for a pipe. Internal whitespace is forbidden.
    secret[:] = secret.strip()
    if not 1 <= len(secret) <= 4096 or not all(33 <= byte <= 126 for byte in secret):
        secret[:] = b"\x00" * len(secret)
        raise Rejected("credential_invalid")
    return secret


@contextlib.contextmanager
def credential_memfd(secret):
    fd = None
    try:
        require(hasattr(os, "memfd_create"), "sealed_memfd_unavailable")
        fd = os.memfd_create("eva-responses-credential", os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
        require(fd >= 3, "credential_fd_not_private")
        os.fchmod(fd, 0o600)
        offset = 0
        while offset < len(secret):
            offset += os.write(fd, memoryview(secret)[offset:])
        fcntl.fcntl(fd, F_ADD_SEALS, SEALS)
        require(fcntl.fcntl(fd, F_GET_SEALS) & SEALS == SEALS, "credential_sealing_failed")
        secret[:] = b"\x00" * len(secret)
        yield fd
    finally:
        secret[:] = b"\x00" * len(secret)
        if fd is not None:
            os.close(fd)


def checked_usage(usage, price, input_upper, output_limit):
    require(type(usage) is dict and usage.get("service_tier") == "default", "usage_service_tier_mismatch")
    tokens = {field: usage[field] for field in TOKEN_FIELDS}
    require(all(integer(value) for value in tokens.values()), "invalid_usage_counts")
    ordinary = tokens["input_tokens"] - sum(tokens[field] for field in TOKEN_FIELDS[3:])
    require(ordinary >= 0 and tokens["total_tokens"] == tokens["input_tokens"] + tokens["output_tokens"]
            and tokens["input_tokens"] <= input_upper and tokens["output_tokens"] <= output_limit,
            "usage_exceeds_bounds")
    reasoning = usage.get("reasoning_tokens")
    require(reasoning is None or integer(reasoning, 0, tokens["output_tokens"]), "invalid_reasoning_usage")
    amount = cost(ordinary, price["input_micro_usd_per_mtok"]) + cost(tokens["output_tokens"], price["output_micro_usd_per_mtok"])
    for token_field, rate in zip(TOKEN_FIELDS[3:], ("read_micro_usd_per_mtok", "write_30m_micro_usd_per_mtok", "write_12h_micro_usd_per_mtok")):
        amount += cost(tokens[token_field], price["cache"][rate])
    return dict(tokens, reasoning_tokens=reasoning, service_tier=usage.get("service_tier")), amount


def checked_receipts(events, plan):
    rows = []
    cumulative = 0
    for event in events:
        if event.get("check") != "live":
            continue
        require(len(rows) < plan["max_requests"], "too_many_requests")
        fields = ("attempt", "fixture", "model", "stream", "elapsed_ms", "first_output_text_ms", "http",
                  "request_sha256", "request_bytes", "input_upper_tokens", "reserved_micro_usd",
                  "accounting", "estimated_micro_usd", "cumulative_reserved_micro_usd", "response_id", "response_model")
        row = {field: event[field] for field in fields}
        require(row["fixture"] == plan["fixture"] and row["model"] == MODEL and row["attempt"] == len(rows) + 1,
                "request_identity_mismatch")
        require(type(row["stream"]) is bool and row["stream"] is plan["initial_request"]["stream"], "stream_mismatch")
        require(integer(row["elapsed_ms"]) and (row["first_output_text_ms"] is None
                or integer(row["first_output_text_ms"], 0, row["elapsed_ms"])), "invalid_timing")
        require(integer(row["request_bytes"], 1, plan["max_request_bytes"])
                and row["input_upper_tokens"] == row["request_bytes"] + plan["input_margin_tokens"]
                and isinstance(row["request_sha256"], str) and HEX.fullmatch(row["request_sha256"]), "invalid_request_receipt")
        if not rows:
            require(row["request_sha256"] == plan["initial_request_sha256"]
                    and row["request_bytes"] == plan["initial_request_bytes"], "approved_request_changed")
        expected_reserve = reserve(row["input_upper_tokens"], plan["max_output_tokens"], plan["price"])
        require(row["reserved_micro_usd"] == expected_reserve
                and integer(row["estimated_micro_usd"], 0, expected_reserve), "invalid_reservation")
        cumulative += expected_reserve
        require(row["cumulative_reserved_micro_usd"] == cumulative, "cumulative_reservation_mismatch")
        require(row["http"] is None or integer(row["http"], 100, 599), "invalid_http_status")
        for field in ("response_id", "response_model"):
            require(row[field] is None or isinstance(row[field], str) and SAFE_ID.fullmatch(row[field]), "unsafe_response_identifier")
        if row["accounting"] == "provider_usage":
            usage, amount = checked_usage(event["usage"], plan["price"], row["input_upper_tokens"], plan["max_output_tokens"])
            require(amount == row["estimated_micro_usd"] and row["response_id"] is not None
                    and row["response_model"] == MODEL, "usage_cost_or_model_mismatch")
            row["usage"] = usage
        elif row["accounting"] == "unknown_billing":
            require(row["estimated_micro_usd"] == expected_reserve, "unknown_billing_released")
            row["usage"] = None
        elif row["accounting"] == "released_before_dispatch":
            require(row["estimated_micro_usd"] == 0 and row["http"] is None, "invalid_release")
            row["usage"] = None
        else:
            raise Rejected("unknown_accounting_mode")
        rows.append(row)
    return rows


def safe_receipt_observations(events, plan):
    """Preserve numeric evidence even when it cannot be accepted as valid.

    These are observations, never successful acceptance or a trusted invoice.
    In particular, a cost greater than reserve must remain visible in a failed
    report rather than being silently replaced by zero.
    """
    observations = []
    for event in events:
        if event.get("check") != "live":
            continue
        row = {field: event[field] for field in (
            "attempt", "request_bytes", "input_upper_tokens", "reserved_micro_usd",
            "estimated_micro_usd", "cumulative_reserved_micro_usd", "elapsed_ms", "http")
            if integer(event.get(field))}
        for field in ("response_id", "response_model", "request_sha256"):
            value = event.get(field)
            if isinstance(value, str) and SAFE_ID.fullmatch(value) and not value.startswith("sk-"):
                row[field] = value
        if event.get("accounting") in ("provider_usage", "unknown_billing", "released_before_dispatch"):
            row["accounting"] = event["accounting"]
        try:
            reported_usage, amount = checked_usage(event.get("usage"), plan["price"], 2**63 - 1, 2**63 - 1)
            row.update(reported_usage=reported_usage, recomputed_reported_micro_usd=amount)
        except (Rejected, KeyError, TypeError, ValueError):
            row["usage_valid_for_cost_recomputation"] = False
        observations.append(row)
        if len(observations) >= plan["max_requests"] + 1:
            break
    return observations


def ledger_snapshot(profile):
    path = profile / "usage-ledger.json"
    if not path.exists():
        return dict(spent_micro_usd=0, monthly_spent_micro_usd=0, unknown_billing=0,
                    active_reserve_micro_usd=0, open_reservations=0)
    data = strict_json(private_read(path))
    require(type(data) is dict and type(data.get("reserved")) is dict, "invalid_ledger")
    require(all(type(row) is dict for row in data["reserved"].values()), "invalid_ledger")
    result = {field: data[field] for field in ("spent_micro_usd", "monthly_spent_micro_usd", "unknown_billing")}
    amounts = [row["micro_usd"] for row in data["reserved"].values()]
    require(all(integer(value) for value in (*result.values(), *amounts)), "invalid_ledger")
    return dict(result, active_reserve_micro_usd=sum(amounts), open_reservations=len(amounts))


def reconcile(ledger, rows, cap):
    spend = sum(row["estimated_micro_usd"] for row in rows)
    unknown = sum(row["accounting"] == "unknown_billing" for row in rows)
    require(ledger["active_reserve_micro_usd"] == 0 and ledger["open_reservations"] == 0
            and ledger["spent_micro_usd"] == spend and ledger["monthly_spent_micro_usd"] == spend
            and ledger["unknown_billing"] == unknown and spend <= cap
            and sum(row["reserved_micro_usd"] for row in rows) <= cap, "ledger_reconciliation_failed")


def live(directory, approved, credential_fd=None):
    # Missing approval fails before even starting offline daemon inspection.
    require(isinstance(approved, str) and HEX.fullmatch(approved), "approval_missing_or_mismatched")
    manifest, actual, network = load_manifest(directory, approved, with_network_snapshot=True)
    require(not (directory / "approval-used.json").exists(), "approval_already_consumed")
    with verified_copy(directory, manifest) as (binary, root):
        require(network_policy_digest() == network["exact_sha256"], "network_policy_changed")
        try:
            check_credential_channel(credential_fd)
        except Rejected as error:
            return dict(status="rejected", reason=str(error), actual_requests=0,
                        requests_dispatched_unknown=False)
        consume_approval(directory, actual, manifest["run_id"])
        report = dict(schema="eva-responses-acceptance-report/v1", scope="openai_live",
                      manifest_sha256=actual, binary_sha256=manifest["binary_sha256"], model=MODEL,
                      proxy_policy=manifest.get("proxy_policy", "exact"),
                      approved_network_policy_sha256=network["approved_sha256"],
                      runtime_network_exact_sha256=network["exact_sha256"],
                      started_at_unix=int(time.time()), budget_micro_usd=manifest["budget_micro_usd"],
                      passed=False, cases=[], cumulative_reserved_micro_usd=0,
                      estimated_micro_usd=0, unknown_billing=0, actual_requests=0,
                      accounted_request_count=0, requests_dispatched_unknown=False,
                      unobserved_reservation_allowance_micro_usd=0, invoice_verified=False)
        report_path = directory / "run-report.json"
        write_new(report_path, canonical(report))
        current_profile = None
        try:
            secret = read_key(credential_fd)
            with credential_memfd(secret) as fd:
                for entry in manifest["fixtures"]:
                    # Trust files can change while a human enters a key. Check
                    # again before each process that may perform a paid POST.
                    require(network_policy_digest() == network["exact_sha256"], "network_policy_changed")
                    fixture, plan = entry["name"], entry["plan"]
                    remaining = manifest["budget_micro_usd"] - report["cumulative_reserved_micro_usd"]
                    require(remaining >= plan["initial_reserved_micro_usd"], "reservation_cap_reached")
                    current_profile = root / ("live-" + fixture)
                    current_profile.mkdir(mode=0o700)
                    config = config_for(fixture, remaining, manifest["timeout_ms"])
                    config["credential"] = {"source": "fd", "fd": fd}
                    # If the runner dies now, this entire allowance may have
                    # been consumed. A plan is never resumable after this point.
                    report.update(active_fixture=fixture, unobserved_reservation_allowance_micro_usd=remaining,
                                  actual_requests=None, requests_dispatched_unknown=True)
                    replace_private(report_path, canonical(report))
                    events, error, status = invoke(binary, current_profile, config, fixture, live=True,
                                                 credential_fd=fd, network_environment=network["environment"])
                    observed = dict(fixture=fixture, receipt_observations=safe_receipt_observations(events, plan),
                                    exit_code=status, error=error, accounting_verified=False, passed=False)
                    report["cases"].append(observed)
                    replace_private(report_path, canonical(report))
                    rows = checked_receipts(events, plan)
                    ledger = ledger_snapshot(current_profile)
                    reconcile(ledger, rows, remaining)
                    observed.update(attempts=rows, ledger=ledger, accounting_verified=True)
                    report["cumulative_reserved_micro_usd"] += sum(row["reserved_micro_usd"] for row in rows)
                    report["estimated_micro_usd"] += sum(row["estimated_micro_usd"] for row in rows)
                    report["unknown_billing"] += ledger["unknown_billing"]
                    report["accounted_request_count"] += len(rows)
                    report["actual_requests"] = report["accounted_request_count"]
                    report["requests_dispatched_unknown"] = False
                    report["unobserved_reservation_allowance_micro_usd"] = 0
                    markers = [event["result"] for event in events if "result" in event]
                    require(status == 0 and error is None and markers == ["acceptance_" + fixture + "_verified"]
                            and len(rows) == dict(FIXTURES)[fixture]
                            and all(row["accounting"] == "provider_usage" and integer(row["http"], 200, 299)
                                    and row["usage"]["total_tokens"] > 0 for row in rows), "probe_not_verified")
                    if fixture == "grounded":
                        require(rows[0]["first_output_text_ms"] is not None, "stream_not_observed")
                    observed["passed"] = True
                    replace_private(report_path, canonical(report))
                report["passed"] = True
        except Rejected as error:
            report["stopped"] = str(error)
        except (OSError, ValueError, KeyError, TypeError, KeyboardInterrupt):
            report["stopped"] = "invalid_inputs_or_interrupted"
        finally:
            if current_profile is not None:
                try:
                    report["last_ledger"] = ledger_snapshot(current_profile)
                except (OSError, ValueError, KeyError, TypeError, Rejected):
                    report["last_ledger_unreadable"] = True
            report["finished_at_unix"] = int(time.time())
            if report["requests_dispatched_unknown"]:
                report["verified_prior_estimated_micro_usd"] = report["estimated_micro_usd"]
                report["estimated_micro_usd"] = None
            replace_private(report_path, canonical(report))
        return dict(status="live_passed" if report["passed"] else "live_failed", passed=report["passed"],
                    manifest_sha256=actual, actual_requests=report["actual_requests"],
                    cumulative_reserved_micro_usd=report["cumulative_reserved_micro_usd"],
                    estimated_micro_usd=report["estimated_micro_usd"], unknown_billing=report["unknown_billing"],
                    requests_dispatched_unknown=report["requests_dispatched_unknown"],
                    unobserved_reservation_allowance_micro_usd=report["unobserved_reservation_allowance_micro_usd"])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    prepare_parser = modes.add_parser("prepare", help="create an inspectable manifest without credentials or network")
    prepare_parser.add_argument("--binary", required=True, type=Path)
    prepare_parser.add_argument("--out", required=True, type=Path, help="new private directory; must not exist")
    prepare_parser.add_argument("--budget-micro-usd", type=int, default=DEFAULT_BUDGET)
    prepare_parser.add_argument("--timeout-ms", type=int, default=20_000)
    prepare_parser.add_argument("--proxy-policy", choices=PROXY_POLICIES, default="exact",
                                help="exact by default; managed-loopback explicitly permits runtime-assigned loopback proxy ports")
    for name in ("verify", "live"):
        mode = modes.add_parser(name, help="offline verification" if name == "verify" else "one explicitly approved paid execution")
        mode.add_argument("--plan", required=True, type=Path)
        if name == "live":
            mode.add_argument("--approve-manifest-sha256", required=True)
            mode.add_argument("--credential-fd", type=int, help="optional bounded key pipe; otherwise hidden TTY prompt")
    args = parser.parse_args(argv)
    os.umask(0o077)
    try:
        if args.mode == "prepare":
            outcome = prepare(args.binary, args.out, args.budget_micro_usd, args.timeout_ms, args.proxy_policy)
        elif args.mode == "verify":
            outcome = verify(args.plan)
        else:
            outcome = live(args.plan, args.approve_manifest_sha256, args.credential_fd)
    except Rejected as error:
        outcome = dict(status="rejected", reason=str(error))
        outcome.update(requests_dispatched_unknown=True) if args.mode == "live" else outcome.update(live_requests=0)
    except (OSError, ValueError, KeyError, TypeError, KeyboardInterrupt):
        outcome = dict(status="rejected", reason="invalid_inputs_or_interrupted")
        outcome.update(requests_dispatched_unknown=True) if args.mode == "live" else outcome.update(live_requests=0)
    print(json.dumps(outcome, sort_keys=True))
    return 1 if outcome["status"] in ("rejected", "live_failed") else 0


if __name__ == "__main__":
    raise SystemExit(main())
