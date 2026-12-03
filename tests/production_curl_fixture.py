#!/usr/bin/env python3
"""Isolated curl subprocess fixtures for an exact normal coordinator binary.

The real coordinator resolves synthetic credentials and runs its normal HTTP
worker. A private mount replaces curl, and a separate network namespace keeps
the fixture offline. This supplies local process/accounting evidence.
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import sys
import time


SYNTHETIC_CREDENTIAL = "synthetic-local-curl-fixture-never-a-real-key"
ENDPOINT = "https://api.openai.com/v1/responses"
PROFILE_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_PROFILE"
GENERATION_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_REQUEST_BASE"
PARENT_NETWORK_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_PARENT_NETWORK"


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def make_wrapper(binary, output):
    binary = binary.resolve(strict=True)
    source = Path(__file__).resolve(strict=True)
    output = output.absolute()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    identity = {"binary": str(binary), "binary_sha256": digest(binary),
                "fixture_source": str(source), "fixture_source_sha256": digest(source)}
    launcher = output / "jcompaniond-fixture"
    launcher.write_text(
        "#!/usr/bin/python3\nimport os, sys\n"
        "if len(sys.argv) != 2: raise SystemExit('fixture requires one private profile')\n"
        f"os.execv('/usr/bin/python3', ['/usr/bin/python3', {str(source)!r}, 'launch', "
        f"'--binary', {str(binary)!r}, '--binary-sha256', {identity['binary_sha256']!r}, "
        f"'--source-sha256', {identity['fixture_source_sha256']!r}, "
        f"'--curl', {str(output / 'curl')!r}, '--profile', sys.argv[1]])\n"
    )
    launcher.chmod(0o500)
    curl = output / "curl"
    curl.write_text(
        "#!/usr/bin/python3\nimport os\n"
        f"os.execv('/usr/bin/python3', ['/usr/bin/python3', {str(source)!r}, 'curl'])\n"
    )
    curl.chmod(0o500)
    identity.update(schema="eva-production-curl-fixture/v1", launcher=str(launcher),
                    launcher_sha256=digest(launcher), curl_sha256=digest(curl),
                    transport="synthetic subprocess in isolated network namespace",
                    real_api_requests=0, synthetic_credential=True)
    (output / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")
    return identity


def launch(args):
    if digest(args.binary) != args.binary_sha256 or digest(__file__) != args.source_sha256:
        raise ValueError("fixture binary or source changed")
    profile = args.profile.absolute()
    profile.mkdir(mode=0o700, parents=True, exist_ok=True)
    log = profile / "provider-fixture-requests.jsonl"
    baseline = len(log.read_text().splitlines()) if log.exists() else 0
    env = dict(os.environ)
    env.pop("EVA_COMPANION_FIXTURE_TRANSPORT", None)
    env.update({PROFILE_ENV: str(profile), GENERATION_ENV: str(baseline),
                PARENT_NETWORK_ENV: os.readlink("/proc/self/ns/net"),
                "EVA_COMPANION_OPENAI_API_KEY": SYNTHETIC_CREDENTIAL})
    command = ["bwrap", "--unshare-net", "--ro-bind", "/", "/", "--dev", "/dev",
               "--bind", str(profile.parent), str(profile.parent),
               "--ro-bind", str(args.curl), "/usr/bin/curl", "--",
               str(args.binary), str(profile)]
    os.execvpe(command[0], command, env)


def curl_fixture():
    profile = Path(os.environ[PROFILE_ENV])
    fields = {}
    for line in sys.stdin.read(256 * 1024).splitlines():
        name, value = line.split(" = ", 1)
        fields.setdefault(name, []).append(json.loads(value))
    request = json.loads(fields["data-binary"][0])
    headers = fields["header"]
    checks = {
        "endpoint_matches": fields["url"] == [ENDPOINT],
        "method_matches": fields["request"] == ["POST"],
        "synthetic_authorization_matches":
            headers.count("Authorization: Bearer " + SYNTHETIC_CREDENTIAL) == 1,
        "credential_environment_removed": not any(
            name in os.environ for name in ("EVA_COMPANION_OPENAI_API_KEY", "OPENAI_API_KEY")),
        "network_namespace_isolated":
            os.readlink("/proc/self/ns/net") != os.environ[PARENT_NETWORK_ENV],
    }
    if not all(checks.values()):
        raise ValueError("production subprocess fixture boundary failed")
    lock = profile / "provider-curl-fixture.lock"
    with lock.open("a") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        log = profile / "provider-fixture-requests.jsonl"
        previous = log.read_text().splitlines() if log.exists() else []
        index = len(previous) - int(os.environ[GENERATION_ENV])
        with log.open("a") as output:
            output.write(json.dumps(request, ensure_ascii=False) + "\n")
        ledger_path = profile / "usage-ledger.json"
        ledger = json.loads(ledger_path.read_text())
        checks.update(request_index=index,
                      reservation_persisted_before_dispatch=bool(ledger["reserved"]),
                      pid=os.getpid())
        with (profile / "provider-curl-fixture-observations.jsonl").open("a") as output:
            output.write(json.dumps(checks) + "\n")
        responses = json.loads((profile / "provider-fixture-responses.json").read_text())
        response = responses[index]
    if response.get("hold"):
        deadline = time.monotonic() + 60
        while not (profile / "provider-curl-fixture-release").exists():
            if time.monotonic() >= deadline:
                raise TimeoutError("local fixture release deadline")
            time.sleep(.01)
    delay = response.get("delay_ms", 0)
    if delay:
        time.sleep(min(delay / 1000, 30))
    body = response["body"]
    if request.get("stream") and 200 <= response["status"] < 300:
        for message in body.get("output", []):
            for part in message.get("content", []):
                if part.get("type") == "output_text":
                    event = {"type": "response.output_text.delta", "delta": part["text"]}
                    sys.stdout.write("data: " + json.dumps(event) + "\n\n")
        body = {"type": "response.completed", "response": body}
        sys.stdout.write("data: " + json.dumps(body) + "\n\n")
    else:
        sys.stdout.write(json.dumps(body))
    sys.stdout.write("\n" + str(response["status"]))
    sys.stdout.flush()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="operation", required=True)
    create = commands.add_parser("make-wrapper")
    create.add_argument("--binary", type=Path, required=True)
    create.add_argument("--output", type=Path, required=True)
    run = commands.add_parser("launch")
    run.add_argument("--binary", type=Path, required=True)
    run.add_argument("--binary-sha256", required=True)
    run.add_argument("--source-sha256", required=True)
    run.add_argument("--curl", type=Path, required=True)
    run.add_argument("--profile", type=Path, required=True)
    commands.add_parser("curl")
    args = parser.parse_args()
    if args.operation == "make-wrapper":
        print(json.dumps(make_wrapper(args.binary, args.output)))
    elif args.operation == "launch":
        launch(args)
    else:
        curl_fixture()


if __name__ == "__main__":
    main()
