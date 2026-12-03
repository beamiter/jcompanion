#!/usr/bin/env python3
"""Normal coordinator subprocess tests in an offline curl fixture namespace.

This supplies synthetic process, credential-reference and accounting evidence.
Real Responses API acceptance uses its separately authorized live runner.
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time


SYNTHETIC_CREDENTIAL = "synthetic-local-curl-fixture-never-a-real-key"
ENDPOINT = "https://api.openai.com/v1/responses"
MODE_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE"
NETWORK_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_PARENT_NETWORK"
CURL_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_CURL_SHA256"
SOURCE_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_SOURCE_SHA256"
UID_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_UID"
GID_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_GID"
HOST_USERS_ENV = "JCOMPANION_LOCAL_CURL_FIXTURE_HOST_USERS"


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def require_isolation():
    if (os.environ.get(MODE_ENV) != "1"
            or os.readlink("/proc/self/ns/net") == os.environ[NETWORK_ENV]
            or digest("/usr/bin/curl") != os.environ[CURL_ENV]
            or digest(__file__) != os.environ[SOURCE_ENV]
            or os.geteuid() != int(os.environ[UID_ENV])
            or os.getegid() != int(os.environ[GID_ENV])):
        raise ValueError("local curl fixture isolation changed")
    if os.environ[HOST_USERS_ENV] == "1":
        status = dict(line.split(":", 1) for line in Path("/proc/self/status").read_text().splitlines())
        if (status["NoNewPrivs"].strip() != "1"
                or any(int(status[field].strip(), 16) != 0
                       for field in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"))):
            raise ValueError("privileged fixture setup retained process privileges")


def configure_synthetic_credentials(environment):
    require_isolation()
    environment.pop("EVA_COMPANION_FIXTURE_TRANSPORT", None)
    environment["EVA_COMPANION_OPENAI_API_KEY"] = SYNTHETIC_CREDENTIAL


def run_fixture(output, command, preserve_host_users=False):
    output = output.absolute()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    source = Path(__file__).resolve(strict=True)
    curl = output / "curl"
    curl.write_text(
        "#!/usr/bin/python3\nimport os,sys\n"
        f"os.execv('/usr/bin/python3', ['/usr/bin/python3', {str(source)!r}, 'curl', *sys.argv[1:]])\n"
    )
    curl.chmod(0o500)
    identity = {"schema": "eva-production-curl-fixture/v1",
                "transport": "synthetic subprocess in isolated network namespace",
                "fixture_source_sha256": digest(source), "curl_sha256": digest(curl),
                "command": command, "real_api_requests": 0, "synthetic_credential": True,
                "host_user_namespace_preserved": preserve_host_users,
                "test_uid": os.geteuid()}
    (output / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")
    env = dict(os.environ)
    env.update({MODE_ENV: "1", NETWORK_ENV: os.readlink("/proc/self/ns/net"),
                CURL_ENV: identity["curl_sha256"], SOURCE_ENV: identity["fixture_source_sha256"],
                UID_ENV: str(os.geteuid()), GID_ENV: str(os.getegid()),
                HOST_USERS_ENV: "1" if preserve_host_users else "0"})
    argv = ["bwrap", "--unshare-net", "--dev-bind", "/", "/",
            "--ro-bind", str(curl), "/usr/bin/curl", "--", *command]
    if preserve_host_users:
        # Native launcher ownership checks need the host's root UID to retain
        # its identity. Privilege is used for namespace setup, then dropped
        # before the test harness or coordinator starts.
        preserved = [MODE_ENV, NETWORK_ENV, CURL_ENV, SOURCE_ENV, UID_ENV, GID_ENV, HOST_USERS_ENV,
                     "XDG_SESSION_ID", "HOME", "PATH", "USER", "LOGNAME"]
        argv = ["sudo", "-n", "--preserve-env=" + ",".join(preserved),
                *argv[:-len(command)], "/usr/bin/setpriv", "--reuid", str(os.geteuid()),
                "--regid", str(os.getegid()), "--init-groups", "--no-new-privs",
                "--bounding-set=-all", "--inh-caps=-all", "--ambient-caps=-all", *command]
    result = subprocess.run(argv, env=env)
    identity.update(exit_code=result.returncode, passed=result.returncode == 0)
    (output / "result.json").write_text(json.dumps(identity, indent=2) + "\n")
    return result.returncode


def curl_fixture(arguments):
    require_isolation()
    parent = os.getppid()
    argv = [os.fsdecode(value) for value in Path(f"/proc/{parent}/cmdline").read_bytes().split(b"\0") if value]
    if len(argv) != 2:
        raise ValueError("fixture requires the normal daemon profile entry")
    profile = Path(argv[1])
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
        "curl_policy_matches": arguments[0] == "-q"
            and arguments[arguments.index("--proto") + 1] == "=https"
            and arguments[arguments.index("--max-redirs") + 1] == "0"
            and arguments[arguments.index("--config") + 1] == "-",
        "network_namespace_isolated": True,
        "original_uid_preserved": True,
    }
    if not all(checks.values()):
        raise ValueError("production subprocess fixture boundary failed")
    birth = Path(f"/proc/{parent}/stat").read_text().rsplit(") ", 1)[1].split()[19]
    counter = profile / f"provider-curl-fixture-{parent}-{birth}.json"
    with (profile / "provider-curl-fixture.lock").open("a") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        index = json.loads(counter.read_text())["requests"] if counter.exists() else 0
        with (profile / "provider-fixture-requests.jsonl").open("a") as output:
            output.write(json.dumps(request, ensure_ascii=False) + "\n")
        ledger = json.loads((profile / "usage-ledger.json").read_text())
        checks.update(request_index=index, reservation_persisted_before_dispatch=bool(ledger["reserved"]),
                      pid=os.getpid())
        with (profile / "provider-curl-fixture-observations.jsonl").open("a") as output:
            output.write(json.dumps(checks) + "\n")
        response = json.loads((profile / "provider-fixture-responses.json").read_text())[index]
        counter.write_text(json.dumps({"requests": index + 1}))
    if response.get("hold"):
        deadline = time.monotonic() + 60
        while not (profile / "provider-curl-fixture-release").exists():
            if time.monotonic() >= deadline:
                raise TimeoutError("local fixture release deadline")
            time.sleep(.01)
    if response.get("delay_ms"):
        time.sleep(min(response["delay_ms"] / 1000, 30))
    body = response["body"]
    if request.get("stream") and 200 <= response["status"] < 300:
        for message in body.get("output", []):
            for part in message.get("content", []):
                if part.get("type") == "output_text":
                    event = {"type": "response.output_text.delta", "delta": part["text"]}
                    sys.stdout.write("data: " + json.dumps(event) + "\n\n")
        sys.stdout.write("data: " + json.dumps({"type": "response.completed", "response": body}) + "\n\n")
    else:
        sys.stdout.write(json.dumps(body))
    sys.stdout.write("\n" + str(response["status"]))
    sys.stdout.flush()


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "curl":
        curl_fixture(sys.argv[2:])
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=["run"])
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--preserve-host-users", action="store_true",
                        help="use sudo namespace setup and drop back to the caller for native ownership tests")
    if "--" not in sys.argv:
        parser.error("provide the isolated test command after --")
    separator = sys.argv.index("--")
    args = parser.parse_args(sys.argv[1:separator])
    command = sys.argv[separator + 1:]
    if not command:
        parser.error("provide the isolated test command after --")
    raise SystemExit(run_fixture(args.output, command, args.preserve_host_users))


if __name__ == "__main__":
    main()
