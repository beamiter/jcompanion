"""Local budget accounting across live failure-quality benchmark reports."""

from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import stat


@contextmanager
def _private_directory(directory):
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(fd)
        if info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700:
            raise ValueError("The campaign directory must be owned and have mode 0700")
        yield fd
    finally:
        os.close(fd)


@contextmanager
def campaign_lock(directory: Path):
    """Hold the campaign's non-blocking exclusive lock through admission and dispatch."""
    with _private_directory(directory) as directory_fd:
        fd = os.open(".quality-campaign.lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK,
                     0o600, dir_fd=directory_fd)
        try:
            info = os.fstat(fd)
            if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid()
                    or info.st_nlink != 1 or stat.S_IMODE(info.st_mode) != 0o600):
                raise ValueError("The campaign lock must be an owned, single-link, regular mode-0600 file")
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise ValueError("Another live quality run holds the campaign lock") from error
            yield
        finally:
            os.close(fd)


def _unique_members(pairs):
    fields = {}
    for name, value in pairs:
        if name in fields:
            raise ValueError("Duplicate JSON member")
        fields[name] = value
    return fields


def _invalid_constant(_):
    raise ValueError("Invalid JSON number")


def _report_rows(report):
    for line in report:
        if not line.endswith(b"\n"):
            raise ValueError("Partial report line")
        row = json.loads(line, object_pairs_hook=_unique_members, parse_constant=_invalid_constant)
        if not isinstance(row, dict):
            raise ValueError("Report event must be a JSON object")
        yield row


def _amount(row, field):
    amount = row.get(field)
    if type(amount) is not int or amount < 0:
        raise ValueError(f"Invalid {field} in report event")
    return amount


def _matching_attempt(row, original):
    return original is not None and all(
        type(row.get(field)) is type(original.get(field)) and row.get(field) == original.get(field)
        for field in ("case", "model", "repetition")
    )


def _report_totals(report):
    rows = _report_rows(report)
    plan = next(rows, {})
    if plan.get("event") != "plan":
        raise ValueError("Report must begin with a plan event")
    jobs = _amount(plan, "jobs")
    budget = _amount(plan, "budget_micro_usd")
    totals = dict(estimated_micro_usd=0, retained_micro_usd=0, reserved_micro_usd=0, requests=0)
    pending = {}
    unknown = {}
    stopped = False
    complete = False
    for row in rows:
        event = row.get("event")
        if complete:
            raise ValueError("Unexpected event after the report ended")
        if event == "complete":
            if stopped or pending or totals["requests"] != jobs:
                raise ValueError("Complete report has unfinished jobs")
            complete = True
            continue

        index = _amount(row, "index")
        if event == "reconciled":
            prior = unknown.pop(index, None)
            if not _matching_attempt(row, prior):
                raise ValueError("Reconciliation must match one previously recorded unknown outcome")
            totals["retained_micro_usd"] -= prior["retained_micro_usd"]
            totals["estimated_micro_usd"] += _amount(row, "estimated_micro_usd")
            continue

        if event == "reserved":
            reserve = _amount(row, "reserved_micro_usd")
            if stopped or index != totals["requests"] + 1 or index > jobs or not reserve:
                raise ValueError("Invalid reservation order or amount")
            totals["requests"] += 1
            totals["reserved_micro_usd"] += reserve
            if totals["reserved_micro_usd"] > budget:
                raise ValueError("Report reservations exceed the plan budget")
            pending[index] = row
            continue

        reservation = pending.pop(index, None)
        if not _matching_attempt(row, reservation):
            raise ValueError("Outcome does not match the pending reservation")
        reserve = reservation["reserved_micro_usd"]
        if event == "unknown":
            if _amount(row, "retained_micro_usd") != reserve:
                raise ValueError("Unknown outcome must retain the full reservation")
            totals["retained_micro_usd"] += reserve
            unknown[index] = row
            stopped = True
        elif event in ("result", "over_reservation"):
            actual = _amount(row, "estimated_micro_usd")
            if (actual > reserve) != (event == "over_reservation"):
                raise ValueError("Outcome cost does not match its settlement event")
            totals["estimated_micro_usd"] += actual
            stopped |= event == "over_reservation"
        else:
            raise ValueError("Unrecognized report event")

    totals["retained_micro_usd"] += sum(row["reserved_micro_usd"] for row in pending.values())
    return totals


def campaign_totals(directory: Path) -> dict:
    """Sum verified usage estimates and unresolved exposure from live JSONL reports."""
    totals = dict(estimated_micro_usd=0, retained_micro_usd=0, reserved_micro_usd=0, requests=0)
    with _private_directory(directory) as directory_fd:
        for name in sorted(os.listdir(directory_fd)):
            if not (name.startswith("live-") and name.endswith(".jsonl")):
                continue
            try:
                fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory_fd)
                with os.fdopen(fd, "rb") as report:
                    info = os.fstat(report.fileno())
                    if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid()
                            or info.st_nlink != 1 or stat.S_IMODE(info.st_mode) & 0o077):
                        raise ValueError("Live reports must be owned, single-link, private regular files")
                    report_totals = _report_totals(report)
            except (OSError, ValueError) as error:
                raise ValueError(f"Cannot account for campaign report {name!r} ({error})") from error
            for field, amount in report_totals.items():
                totals[field] += amount
    return totals
