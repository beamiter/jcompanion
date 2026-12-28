#!/usr/bin/env python3
"""Reviewed memory creation, correction, confidence, scoped search and model consent."""

import argparse
import hashlib
import json
import os
import re
import select
import socket
import sqlite3
import subprocess
import sys
import termios
import time
import unittest
from contextlib import closing
from pathlib import Path

import history_contracts
import ipc_contracts as ipc
from cognition_contracts import CONTINUOUS, CognitionContracts, envelope
from goal_memory_contracts import reply
from tool_contracts import call

FEATURES = CONTINUOUS + ["memory_management_metadata_v1", "memory_confidence_v1"]
LEGACY = CONTINUOUS + ["memory_management_metadata_v1"]
OBSERVATIONS = []


class Confidence(CognitionContracts):
    def host(self, name, features=FEATURES):
        return super().host(name, features)

    def approve(self, host, context, review):
        host.send(
            {
                "type": "memory_approve",
                "context": context,
                "review_id": review["id"],
                "digest": review["digest"],
            }
        )
        return host.until("memory_result")["status"]

    def put(self, host, context, key, value, expected=None, *, scope=None, expires_at=None):
        change = {
            "operation": "put",
            "scope": scope or {"kind": "project", "id": "alpha"},
            "key": key,
            "value": value,
            "expected_revision": expected,
            "source_event_id": "explicit-confidence-fixture",
            "expires_at": expires_at,
        }
        host.send({"type": "memory_propose", "context": context, "change": change})
        review = host.until("memory_review")["review"]
        self.assertEqual(self.approve(host, context, review), "committed")
        host.send(
            {
                "type": "memory_list",
                "context": context,
                "scope": change["scope"],
                "query": key,
                "before_id": None,
            }
        )
        return host.until("memory_list_with_metadata")["entries"][0]

    def row(self, host, context, entry_id):
        host.send(
            {
                "type": "memory_list",
                "context": context,
                "scope": {"kind": "project", "id": "alpha"},
                "query": "",
                "before_id": entry_id + 1,
            }
        )
        row = host.until("memory_list_with_metadata")["entries"][0]
        self.assertEqual(row["entry"]["id"], entry_id)
        return row

    def assess(self, host, context, row, value, half_life_ms=None):
        change = {
            "operation": "set_confidence",
            "id": row["entry"]["id"],
            "expected_revision": row["entry"]["revision"],
            "confidence_permille": value,
        }
        if half_life_ms is not None:
            change["half_life_ms"] = half_life_ms
        host.send({"type": "memory_propose", "context": context, "change": change})
        review = host.until("memory_review")["review"]
        self.assertEqual(review["change"], change)
        self.assertEqual(review["target"], row["entry"])
        self.assertEqual(self.approve(host, context, review), "committed")
        return self.row(host, context, row["entry"]["id"])

    def memories_sent(self):
        for message in self.requests()[-1]["input"]:
            for content in message.get("content", []):
                if not isinstance(content, dict):
                    continue
                try:
                    data = json.loads(content.get("text", ""))
                except ValueError:
                    continue
                if "untrusted_world_snapshot" in data:
                    return data["untrusted_world_snapshot"]["untrusted_memory"]
        self.fail("the request omitted its typed world snapshot")

    def test_missing_pause_setting_refuses_reads_and_resume_across_restart(self):
        host = self.host("pause-original")
        context = host.context(project="alpha")
        body = "private paused note"
        original = self.put(host, context, "tone", body)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        host.close()
        self.stop()

        path = self.profile / "memory.sqlite"
        paused = path.read_bytes()
        with closing(sqlite3.connect(path)) as db:
            self.assertEqual(db.execute("DELETE FROM settings WHERE key='paused'").rowcount, 1)
            db.commit()
        damaged = path.read_bytes()
        self.assertNotEqual(damaged, paused)

        self.start()
        host = self.host("pause-damaged")
        context = host.context(project="alpha")
        scope = {"kind": "project", "id": "alpha"}
        host.send({"type": "memory_pause", "paused": False})
        self.assertEqual(host.until("memory_result")["status"], "memory_unavailable")
        host.send(dict(type="memory_list", context=context, scope=scope, query="", before_id=None))
        result = host.until("memory_result")
        self.assertEqual(result["status"], "memory_unavailable")
        self.assertNotIn(body, json.dumps([result, *host.pending]))
        host.close()
        self.stop()
        self.assertEqual(path.read_bytes(), damaged)

        path.write_bytes(paused)
        self.start()
        host = self.host("pause-restored")
        context = host.context(project="alpha")
        host.send(dict(type="memory_list", context=context, scope=scope, query="", before_id=None))
        page = host.until("memory_list_with_metadata")
        self.assertTrue(page["paused"])
        self.assertEqual(page["entries"], [original])
        host.send({"type": "memory_pause", "paused": False})
        self.assertEqual(host.until("memory_result")["status"], "resumed")

    def test_reviewed_confidence_ranking_keeps_context_grants_and_project_isolation(
        self,
    ):
        self.provider([{"status": 200, "body": envelope(reply())} for _ in range(4)])
        host = self.host("confidence-context")
        context = host.context(project="alpha")
        first = self.put(host, context, "architecture", "reviewed older architecture")
        self.put(host, context, "testing", "newer testing context")
        assessed = self.assess(host, context, first, 900)
        self.assertEqual(assessed["metadata"]["confidence"]["permille"], 900)
        self.assertEqual(assessed["entry"]["revision"], first["entry"]["revision"] + 1)
        self.assertEqual(
            assessed["metadata"]["updated_at"], first["metadata"]["updated_at"]
        )
        self.assertEqual(
            self.ask(host, context, "before-memory-grant")["status"], "generated"
        )
        self.assertEqual(self.memories_sent(), [])
        host.send(
            {
                "type": "memory_use",
                "context": context,
                "scopes": [{"kind": "project", "id": "alpha"}],
            }
        )
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(
            self.ask(host, context, "after-memory-grant")["status"], "generated"
        )
        memories = self.memories_sent()
        self.assertTrue(memories[0]["text"].endswith("reviewed older architecture"))
        self.assertEqual(memories[0]["user_confidence"]["permille"], 900)
        host.send({"type": "memory_use", "context": context, "scopes": []})
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(
            self.ask(host, context, "after-memory-revoke")["status"], "generated"
        )
        self.assertEqual(self.memories_sent(), [])
        other = host.context(project="beta", revision=2)
        self.assertEqual(self.ask(host, other, "other-project")["status"], "generated")
        self.assertEqual(self.memories_sent(), [])
        host.send(
            {
                "type": "memory_propose",
                "context": other,
                "change": {
                    "operation": "set_confidence",
                    "id": first["entry"]["id"],
                    "expected_revision": assessed["entry"]["revision"],
                    "confidence_permille": 1000,
                },
            }
        )
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "rank_first": "architecture",
                "confidence": 900,
                "revoked_memory_count": 0,
                "cross_project_memory_count": 0,
            }
        )

    def test_legacy_frames_hide_confidence_and_body_correction_clears_it(self):
        modern = self.host("confidence-modern")
        context = modern.context(project="alpha")
        first = self.put(modern, context, "architecture", "original architecture")
        assessed = self.assess(modern, context, first, 800)
        legacy = self.host("confidence-legacy", LEGACY)
        old_context = legacy.context(project="alpha")
        old = self.row(legacy, old_context, first["entry"]["id"])
        self.assertNotIn("confidence", old["metadata"])
        legacy.send(
            {
                "type": "memory_propose",
                "context": old_context,
                "change": {
                    "operation": "set_confidence",
                    "id": old["entry"]["id"],
                    "expected_revision": old["entry"]["revision"],
                    "confidence_permille": 1000,
                },
            }
        )
        self.assertEqual(
            legacy.until("memory_result")["status"], "memory_confidence_not_negotiated"
        )
        corrected = self.put(
            legacy,
            old_context,
            "architecture",
            "corrected architecture",
            old["entry"]["revision"],
        )
        current = self.row(modern, context, first["entry"]["id"])
        self.assertEqual(current["entry"], corrected["entry"])
        self.assertNotIn("confidence", current["metadata"])
        modern.send(
            {
                "type": "memory_propose",
                "context": context,
                "change": {
                    "operation": "set_confidence",
                    "id": first["entry"]["id"],
                    "expected_revision": assessed["entry"]["revision"],
                    "confidence_permille": 900,
                },
            }
        )
        self.assertEqual(modern.until("memory_result")["status"], "memory_conflict")
        self.assertNotIn(
            "confidence", self.row(modern, context, first["entry"]["id"])["metadata"]
        )
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "legacy_change_rejected": True,
                "stale_revision_rejected": True,
                "body_edit_clears_confidence": True,
            }
        )

    def test_plain_text_provider_also_receives_reviewed_confidence_under_consent(self):
        self.provider(
            [
                {"status": 200, "body": envelope("Synthetic local answer")}
                for _ in range(2)
            ],
            decision="v1",
            structured_outputs=False,
        )
        host = self.host("confidence-text-provider")
        context = host.context(project="alpha")
        row = self.put(host, context, "legacy-text", "reviewed text provider context")
        self.assess(host, context, row, 650)
        host.send(
            {
                "type": "memory_use",
                "context": context,
                "scopes": [{"kind": "project", "id": "alpha"}],
            }
        )
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(
            self.ask(host, context, "v1-confidence")["status"], "generated"
        )
        request = json.dumps(self.requests()[-1])
        self.assertIn("user_confidence", request)
        self.assertIn("650", request)
        host.send({"type": "memory_use", "context": context, "scopes": []})
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(self.ask(host, context, "v1-revoked")["status"], "generated")
        self.assertNotIn("user_confidence", json.dumps(self.requests()[-1]))
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "confidence": 650,
                "revoked_confidence_absent": True,
            }
        )

    def test_question_recalls_an_older_procedure_for_both_provider_formats(self):
        features = FEATURES + ["memory_typed_v1"]
        alpha_scope = {"kind": "project", "id": "alpha"}
        beta_scope = {"kind": "project", "id": "beta"}
        question = "怎么测量窗口渲染延迟？"
        original = "窗口渲染延迟的基准需要真实呈现回执。fixture-render-receipt"
        foreign = "窗口渲染延迟采用另一个项目的仪器。fixture-foreign-receipt"
        newer = [f"Unrelated bookkeeping memo {index}" for index in range(5)]

        def save_procedure(host, context, scope, value):
            change = {
                "operation": "put",
                "scope": scope,
                "key": "graphics-baseline",
                "value": value,
                "source_event_id": "explicit-relevance-fixture",
                "expected_revision": None,
                "expires_at": None,
            }
            host.send({
                "type": "memory_propose_typed",
                "context": context,
                "kind": "procedure",
                "change": change,
            })
            receipt = host.until("memory_typed_review")
            self.assertEqual(receipt["context"], context)
            self.assertEqual(receipt["kind"], "procedure")
            self.assertEqual(receipt["review"]["change"], change)
            self.assertEqual(self.approve(host, context, receipt["review"]), "committed")

        def use_scopes(host, context, scopes):
            host.send({"type": "memory_use", "context": context, "scopes": scopes})
            self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")

        self.provider([{"status": 200, "body": envelope(reply())} for _ in range(4)])
        host = self.host("project-relevance-v2", features)
        alpha = host.context(project="alpha")
        save_procedure(host, alpha, alpha_scope, original)
        for index, value in enumerate(newer):
            self.put(host, alpha, f"bookkeeping-{index}", value)
        other = self.host("project-relevance-beta", features)
        beta = other.context(project="beta")
        save_procedure(other, beta, beta_scope, foreign)

        self.assertEqual(self.ask(host, alpha, "without-consent", question)["status"], "generated")
        self.assertEqual(self.memories_sent(), [])
        use_scopes(host, alpha, [alpha_scope])
        self.assertEqual(self.ask(host, alpha, "relevant-v2", question)["status"], "generated")
        memories = self.memories_sent()
        self.assertEqual(len(memories), 1)
        chosen = memories[0]
        self.assertEqual(chosen["text"], f"graphics-baseline: {original}")
        self.assertEqual((chosen["kind"], chosen["origin"]), ("procedure", "user"))
        self.assertNotIn("fixture-foreign-receipt", json.dumps(self.requests()[-1]))

        self.assertEqual(
            self.ask(host, alpha, "generic-fallback", "Cedar orchards?")["status"], "generated"
        )
        self.assertEqual(
            [memory["text"] for memory in self.memories_sent()],
            [f"bookkeeping-{index}: {newer[index]}" for index in reversed(range(1, 5))],
        )
        use_scopes(host, alpha, [])
        self.assertEqual(self.ask(host, alpha, "revoked-v2", question)["status"], "generated")
        self.assertEqual(self.memories_sent(), [])

        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.provider(
            [{"status": 200, "body": envelope("Synthetic answer")} for _ in range(2)],
            decision="v1",
            structured_outputs=False,
        )
        host = self.host("project-relevance-v1", features)
        alpha = host.context(project="alpha")
        self.assertEqual(self.ask(host, alpha, "restart-no-grant", question)["status"], "generated")
        self.assertNotIn("fixture-render-receipt", json.dumps(self.requests()[-1]))
        use_scopes(host, alpha, [alpha_scope])
        self.assertEqual(self.ask(host, alpha, "relevant-v1", question)["status"], "generated")
        request = json.dumps(self.requests()[-1])
        self.assertIn("fixture-render-receipt", request)
        self.assertNotIn("fixture-foreign-receipt", request)
        self.assertNotIn("Unrelated bookkeeping memo", request)
        OBSERVATIONS.append({
            "test": self._testMethodName,
            "provider_formats": ["v1", "v2"],
            "older_typed_procedure_recalled": True,
            "fallback_kept": True,
            "cross_project_and_revoked_recall_absent": True,
        })

    def test_read_only_memory_tool_returns_the_same_reviewed_confidence(self):
        self.provider(
            [
                {
                    "status": 200,
                    "body": call(
                        "search_memory",
                        {"query": "architecture", "scope": "project"},
                        "confidence-search",
                    ),
                },
                {"status": 200, "body": envelope(reply())},
            ],
            tools=True,
        )
        host = self.host("confidence-memory-tool")
        context = host.context(project="alpha")
        row = self.put(host, context, "architecture", "reviewed tool memory")
        self.assess(host, context, row, 875)
        host.send(
            {
                "type": "memory_use",
                "context": context,
                "scopes": [{"kind": "project", "id": "alpha"}],
            }
        )
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(
            self.ask(host, context, "tool-confidence")["status"], "generated"
        )
        outputs = [
            item
            for item in self.requests()[-1]["input"]
            if item.get("type") == "function_call_output"
        ]
        self.assertEqual(len(outputs), 1)
        result = json.loads(outputs[0]["output"])
        self.assertEqual(
            result["untrusted_memory"][0]["user_confidence"]["permille"], 875
        )
        OBSERVATIONS.append(
            {"test": self._testMethodName, "confidence": 875, "read_only_tool": True}
        )

    def scope_cli(self, *options):
        return subprocess.run(
            [str(ipc.BINARY), "--memory-scopes", "--socket", str(self.path), *options],
            env=self.env, input="", text=True, capture_output=True, timeout=15, check=False,
        )

    def test_scope_cli_lists_names_only_and_requires_an_explicit_next_page(self):
        self.assertEqual(
            json.loads(self.scope_cli().stdout), {"scopes": [], "next_after": None}
        )
        host = self.host("scope-list")
        context = host.context(project="alpha", task="t1")
        for key in ("key-one", "key-two"):
            self.put(host, context, key, "private-note")
        self.put(host, context, "global-key", "hidden", scope={"kind": "global"})
        self.put(host, context, "task-key", "private-note", scope={"kind": "task", "id": "t1"})
        projects = [f"sample:{i:02d}" for i in range(16)]
        for i, project in enumerate(projects):
            context = host.context(project=project, revision=i + 2)
            self.put(
                host, context, "project-key", "private-note",
                scope={"kind": "project", "id": project},
            )
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        db = self.profile / "memory.sqlite"
        before = db.read_bytes()
        expected = ["global", "project:alpha"] + ["project:" + p for p in projects] + ["task:t1"]
        first = self.scope_cli()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(first.stderr, "")
        self.assertEqual(
            json.loads(first.stdout), {"scopes": expected[:16], "next_after": expected[15]}
        )
        last = self.scope_cli("--after", expected[15])
        self.assertEqual(json.loads(last.stdout), {"scopes": expected[16:], "next_after": None})
        first_zh = self.scope_cli("--zh")
        last_zh = self.scope_cli("--after", expected[15], "--zh")
        for page, names in ((first_zh, expected[:16]), (last_zh, expected[16:])):
            self.assertEqual(page.returncode, 0, page.stderr)
            self.assertEqual([line.strip() for line in page.stdout.splitlines()
                              if line.startswith("  ")], names)
            self.assertNotIn("private-note", page.stdout)
            self.assertNotIn("project-key", page.stdout)
        self.assertIn("--after " + expected[15], first_zh.stdout)
        self.assertNotIn("--after", last_zh.stdout)
        self.assertEqual(db.read_bytes(), before)
        self.assertEqual(self.requests(), [])
        for flags in [("--after",), ("--after", "project:"), ("--after", "bad id"),
                      ("--scope", "global"), ("--after", "global", "--after", "global"),
                      ("--zh", "--zh")]:
            bad = self.scope_cli(*flags)
            self.assertNotEqual(bad.returncode, 0)
            self.assertEqual(bad.stdout, "")
        desktop = history_contracts.DesktopPeer(self.path, "scope-cli-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        locked = self.scope_cli()
        self.assertNotEqual(locked.returncode, 0)
        self.assertEqual(locked.stdout, "")
        self.assertIn("desktop_locked_or_unknown", locked.stderr)

    def search_cli(self, text, scope="project:alpha", *options):
        command = [str(ipc.BINARY), "--memory-search", "--socket", str(self.path)]
        if scope is not None:
            command += ["--scope", scope]
        return subprocess.run(
            [*command, *options],
            env=self.env,
            input=text,
            text=True,
            capture_output=True,
            timeout=15,
            check=False,
        )

    def read_cli(self, *options, answer=""):
        return subprocess.run(
            [str(ipc.BINARY), *options, "--socket", str(self.path)],
            env=self.env, input=answer, text=True, capture_output=True, timeout=15,
        )

    def save_cli(self, args, fields, *, during_review=None):
        with subprocess.Popen(
            [str(ipc.BINARY), *args, "--socket", str(self.path)],
            env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as cli:
            cli.stdin.write(fields.encode())
            cli.stdin.flush()
            prompts = b""
            verb = b"delete permanently" if args[0] == "--memory-delete" else b"save"
            pattern = rb"Type ([0-9a-f]{6}) to " + verb + rb", or press Enter to cancel: $"
            while not (code := re.search(pattern, prompts)):
                self.assertTrue(select.select([cli.stderr], [], [], 3)[0])
                chunk = os.read(cli.stderr.fileno(), 4096)
                self.assertTrue(chunk, prompts)
                prompts += chunk
            if during_review:
                during_review()
            out, err = cli.communicate(code[1] + b"\n", timeout=5)
            return subprocess.CompletedProcess(args, cli.returncode, out.decode(), (prompts + err).decode())

    def test_add_cli_creates_typed_entries_only_in_the_reviewed_scope(self):
        text = "  直接回答\u202e\x1b[0m  "
        for scope, kind in [("global", "note"), ("project:alpha", "preference"),
                            ("task:t1", "procedure"), ("project:beta", "project_knowledge"),
                            ("task:t2", "experience")]:
            args = ["--memory-add", "--scope", scope]
            if kind != "note":
                args.extend(["--kind", kind])
            grant = "" if scope == "global" else "y\n"
            result = self.save_cli(args, f"cli.key-1\r\n{text}\r\n{grant}")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), {"status": "committed", "kind": kind})
            self.assertEqual(result.stderr.count("[y/N]"), grant.count("y"))
            self.assertIn('"action": "create_only"', result.stderr)
            self.assertIn('"model_retrieval_granted": false', result.stderr)
            self.assertIn("直接回答", result.stderr)
            for private in ["\u202e", "\x1b", "source_event_id", "digest"]:
                self.assertNotIn(private, result.stderr)
            duplicate = self.save_cli(args, f"cli.key-1\nreplacement\n{grant}")
            self.assertNotEqual(duplicate.returncode, 0)
            self.assertIn("memory_conflict", duplicate.stderr)
            self.assertEqual(duplicate.stdout, "")
            self.assertNotIn("直接回答", duplicate.stderr)
            listing = self.read_cli("--memory-list", "--scope", scope, answer=grant)
            [row] = json.loads(listing.stdout)["entries"]
            self.assertEqual((row["key"], row["kind"], row["origin"], row["revision"]),
                             ("cli.key-1", kind, "user", 1))
            shown = self.read_cli("--memory-show", str(row["id"]), "--scope", scope,
                                  "--revision", "1", answer=grant + "y\n")
            self.assertEqual(json.loads(shown.stdout)["entry"]["value"], text)
        self.assertFalse(self.requests())

    def test_add_cli_accepts_exact_byte_limits_and_preserves_whitespace(self):
        key = "K" * 128
        text = " " + "é" * 4095 + " "
        result = self.save_cli(["--memory-add", "--scope", "global"], f"{key}\r\n{text}\r\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        listed = self.read_cli("--memory-list", "--scope", "global")
        [row] = json.loads(listed.stdout)["entries"]
        self.assertEqual(row["key"], key)
        shown = self.read_cli("--memory-show", str(row["id"]), "--scope", "global", answer="y\n")
        self.assertEqual(json.loads(shown.stdout)["entry"]["value"], text)
        self.assertFalse(self.requests())

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux canonical input limit")
    def test_add_cli_never_offers_a_truncated_terminal_line_for_review(self):
        # Linux canonical input silently discards bytes past the first 4095.
        # A pipe-only test cannot exercise this kernel line discipline.
        master, slave = os.openpty()
        try:
            attrs = termios.tcgetattr(slave)
            attrs[3] = (attrs[3] | termios.ICANON) & ~termios.ECHO
            termios.tcsetattr(slave, termios.TCSANOW, attrs)
            with subprocess.Popen(
                [str(ipc.BINARY), "--memory-add", "--scope", "global"],
                env=self.env, stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ) as cli:
                data = b"key\n" + b"x" * 5000 + b"\n\n"
                while data:
                    data = data[os.write(master, data):]
                out, err = cli.communicate(timeout=5)
                self.assertNotEqual(cli.returncode, 0)
                self.assertEqual(out, b"")
                self.assertIn(b"4094", err)
                self.assertNotIn(b"create_only", err)
        finally:
            os.close(master)
            os.close(slave)
        self.assertEqual(json.loads(self.scope_cli().stdout)["scopes"], [])

    def test_add_cli_rejects_invalid_fields_declines_and_pause_without_writing(self):
        args = ["--memory-add", "--scope", "project:alpha"]
        for answer in ["n\n", "y\n", "y\nn\n", "y\ny\n", "y\nyes\n", "y\n" + " " * 256 + "y\n"]:
            result = self.read_cli(*args, answer="key\nbody\n" + answer)
            self.assertEqual((result.returncode, result.stdout), (0, ""))
        for options in [["--memory-add"], [*args, "--kind", "command"],
                        [*args, "--scope", "global"], [*args, "--yes"],
                        [*args, "--kind", "note", "--kind", "preference"]]:
            invalid = self.read_cli(*options, answer="key\nbody\ny\ny\n")
            self.assertNotEqual(invalid.returncode, 0)
            self.assertEqual(invalid.stdout, "")
        for fields in ["", "key\n", "bad key\nbody", "键\nbody", "k" * 129 + "\nbody",
                       "key\n  ", "key\nx\0y", "key\n" + "é" * 4096 + "x"]:
            invalid = self.read_cli(*args, answer=fields + "\ny\ny\n")
            self.assertNotEqual(invalid.returncode, 0)
            self.assertEqual(invalid.stdout, "")
            self.assertNotIn("[y/N]", invalid.stderr)
        host = self.host("add-paused")
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        blocked = self.read_cli(*args, answer="key\nbody\ny\ny\n")
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("memory_paused", blocked.stderr)
        self.assertEqual(blocked.stdout, "")
        self.assertEqual(json.loads(self.scope_cli().stdout)["scopes"], [])
        self.assertFalse(self.requests())

    def test_add_cli_stops_on_lock_or_changed_store_during_review(self):
        host = self.host("add-race")
        context = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "add-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, context, False)

        def lock():
            desktop.lock(True)
            self.wait_for_lock(host, context, True)
            desktop.lock(False)
            self.wait_for_lock(host, context, False)

        def change():
            self.put(host, context, "other-key", "other-value")

        for event, reason in [(lock, "desktop_locked_or_unknown"), (change, "memory review expired")]:
            result = self.save_cli(["--memory-add", "--scope", "global"], "new-key\nnew-value\n",
                                   during_review=event)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertIn(reason, result.stderr)
        listing = self.read_cli("--memory-list", "--scope", "global")
        self.assertEqual(json.loads(listing.stdout)["entries"], [])
        self.assertFalse(self.requests())

    def test_edit_cli_replaces_only_the_reviewed_revision_and_clears_old_confidence(self):
        host = self.host("edit-cli")
        context = host.context(project="alpha")
        new = ["--memory-add", "--scope", "project:alpha", "--kind", "procedure",
               "--multiline", "--expires-in", "7d"]
        start = time.time_ns() // 1_000_000
        result = self.save_cli(new, "install\n  build\r\n\r\n..config\r\nend  \r\n.\r\ny\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        deadline = json.loads(result.stdout)["expires_at"]
        self.assertLessEqual(start + 604_800_000, deadline)
        self.assertLessEqual(deadline, time.time_ns() // 1_000_000 + 604_800_000)
        old = self.row(host, context, 1)
        self.assertEqual(old["entry"]["value"], "  build\n\n.config\nend  ")
        self.assertEqual(old["entry"]["expires_at"], deadline)
        assessed = self.assess(host, context, old, 910, 1000)
        args = ["--memory-edit", "1", "--scope", "project:alpha", "--revision", "2"]
        result = self.save_cli([*args, "--multiline"], "y\ny\n  编译\n..\n测试\u202e\n.\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr.count("[y/N]"), 2)
        self.assertIn('"action": "show_for_edit"', result.stderr)
        self.assertIn('"action": "replace_value"', result.stderr)
        self.assertIn('"clear_evidence_and_confidence": true', result.stderr)
        self.assertIn('"model_retrieval_granted": false', result.stderr)
        self.assertIn("build", result.stderr)
        for private in ["\u202e", "source_refs", "source_event_id", "digest"]:
            self.assertNotIn(private, result.stderr)
        self.assertEqual(json.loads(result.stdout), {
            "id": 1, "revision": 3, "status": "committed", "kind": "procedure",
            "expires_at": deadline,
        })
        updated = self.row(host, context, 1)
        self.assertEqual(updated["entry"]["value"], "  编译\n.\n测试\u202e")
        for name in ("created_at", "id", "key", "scope", "expires_at"):
            self.assertEqual(updated["entry"][name], assessed["entry"][name])
        self.assertNotEqual(updated["entry"]["source_event_id"], old["entry"]["source_event_id"])
        self.assertIsNone(updated["metadata"].get("confidence"))
        self.assertEqual(updated["metadata"]["origin"], "user")
        self.assertEqual(updated["metadata"]["source_refs"], [])
        args[-1] = "3"
        override = self.save_cli([*args, "--expires-in", "never", "--kind", "experience"],
                                 "y\ny\nnew body\n")
        self.assertEqual(override.returncode, 0, override.stderr)
        current = self.row(host, context, 1)
        self.assertEqual(current["entry"]["revision"], 4)
        self.assertIsNone(current["entry"]["expires_at"])
        self.assertEqual(current["metadata"]["kind"], "experience")
        self.assertFalse(self.requests())

    def test_edit_cli_stale_wrong_scope_decline_pause_and_noop_preserve_the_entry(self):
        host = self.host("edit-decline")
        context = host.context(project="alpha")
        row = self.put(host, context, "example", "secret-old")
        base = ["--memory-edit", str(row["entry"]["id"]), "--scope", "project:alpha"]
        args = [*base, "--revision", "1"]
        for invalid in [base, [*base, "--revision", "0"], [*base, "--revision", "2"],
                        [*args, "--revision", "1"], [*args, "--kind", "other"],
                        ["--memory-edit", "1", "--revision", "1", "--scope", "global"],
                        ["--memory-edit", "2", *args[2:]]]:
            result = self.read_cli(*invalid, answer="y\ny\nreplacement\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("secret-old", result.stderr)
        for answer in ["n\n", "y\nn\n", "y\ny\nother\n", "y\ny\nother\ny\n"]:
            result = self.read_cli(*args, answer=answer)
            self.assertEqual((result.returncode, result.stdout), (0, ""))
            if "other" not in answer:
                self.assertNotIn("secret-old", result.stderr)
        noop = self.read_cli(*args, answer="y\ny\nsecret-old\n")
        self.assertNotEqual(noop.returncode, 0)
        self.assertIn("memory unchanged", noop.stderr)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        paused = self.read_cli(*args, answer="y\ny\nnew\n")
        self.assertIn("memory_paused", paused.stderr)
        self.assertNotIn("secret-old", paused.stderr)
        self.assertNotEqual(paused.returncode, 0)
        self.assertEqual(self.row(host, context, 1), row)
        self.assertFalse(self.requests())

    def test_edit_cli_rechecks_reused_ids_before_commit_and_locks_during_review(self):
        host = self.host("edit-race")
        context = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "edit-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, context, False)
        row = self.put(host, context, "example", "original")
        args = ["--memory-edit", "1", "--revision", "1", "--scope", "project:alpha"]

        def lock():
            desktop.lock(True)
            self.wait_for_lock(host, context, True)
            desktop.lock(False)
            self.wait_for_lock(host, context, False)

        result = self.save_cli(args, "y\ny\nnew\n", during_review=lock)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("desktop_locked_or_unknown", result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertEqual(self.row(host, context, 1), row)

        # Recreate the very same ID, revision and key *before* the Put
        # proposal. Checking just the revision or generation would accept it.
        with subprocess.Popen(
            [str(ipc.BINARY), *args], env=self.env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as cli:
            cli.stdin.write(b"y\ny\n")
            cli.stdin.flush()
            prompts = b""
            while b"Value (one line" not in prompts:
                self.assertTrue(select.select([cli.stderr], [], [], 3)[0])
                chunk = os.read(cli.stderr.fileno(), 4096)
                self.assertTrue(chunk)
                prompts += chunk
            self.assertIn(b"original", prompts)
            review = self.propose(host, context, {
                "operation": "delete", "id": 1, "expected_revision": 1,
            })
            self.assertEqual(self.approve(host, context, review), "committed")
            replacement = self.put(host, context, "example", "different-secret")
            self.assertEqual(replacement["entry"]["id"], 1)
            cli.stdin.write(b"correction\n")
            cli.stdin.flush()
            while not (code := re.search(rb"Type ([0-9a-f]{6}) to save, or press Enter to cancel: $", prompts)):
                self.assertTrue(select.select([cli.stderr], [], [], 3)[0])
                chunk = os.read(cli.stderr.fileno(), 4096)
                self.assertTrue(chunk)
                prompts += chunk
            out, err = cli.communicate(code[1] + b"\n", timeout=5)
            self.assertNotEqual(cli.returncode, 0)
            self.assertEqual(out, b"")
            self.assertIn(b"missing or changed", err)
            self.assertNotIn(b"different-secret", prompts + err)
        self.assertEqual(self.row(host, context, 1), replacement)
        self.assertFalse(self.requests())

    def test_edit_cli_needs_explicit_renewal_after_expiry(self):
        host = self.host("edit-renew")
        context = host.context(project="alpha")
        review = self.propose(host, context, {
            "operation": "put", "key": "old", "value": "expired-secret",
            "scope": {"kind": "project", "id": "alpha"}, "source_event_id": "test",
            "expected_revision": None, "expires_at": time.time_ns() // 1_000_000 + 1000,
        })
        self.assertEqual(self.approve(host, context, review), "committed")
        time.sleep(1.05)
        args = ["--memory-edit", "1", "--scope", "project:alpha", "--revision", "1"]
        result = self.read_cli(*args, answer="y\ny\nnew\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("memory expired", result.stderr)
        self.assertNotIn("expired-secret", result.stderr)
        start = time.time_ns() // 1_000_000
        result = self.save_cli([*args, "--expires-in", "2h"], "y\ny\nnew\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        fresh = self.row(host, context, 1)["entry"]
        self.assertEqual(fresh["value"], "new")
        self.assertGreaterEqual(fresh["expires_at"], start + 7_200_000)
        self.assertFalse(self.requests())

    def test_write_cli_requires_a_complete_multiline_value_and_a_valid_expiry(self):
        args = ["--memory-add", "--scope", "global", "--multiline"]
        for text in ["key\n\n.\n", "key\nvalue\n", "key\nvalue\n\n", "key\nfoo\0bar\n.\n",
                     "key\n" + "a" * 4096 + "\n" + "b" * 4096 + "\n.\n"]:
            invalid = self.read_cli(*args, answer=text)
            self.assertNotEqual(invalid.returncode, 0)
            self.assertEqual(invalid.stdout, "")
            self.assertNotIn("create_only", invalid.stderr)
        for expiry in ("", "0s", "-1h", "12", "1.5d", "01x", "18446744073709551615d"):
            invalid = self.read_cli(*args, "--expires-in", expiry, answer="key\nvalue\n.\n")
            self.assertNotEqual(invalid.returncode, 0)
            self.assertEqual(invalid.stdout, "")
        stale = self.save_cli([*args, "--expires-in", "1s"], "key\nline\n.\n",
                              during_review=lambda: time.sleep(1.05))
        self.assertNotEqual(stale.returncode, 0)
        self.assertIn("expiry passed", stale.stderr)
        self.assertEqual(stale.stdout, "")
        self.assertEqual(json.loads(self.scope_cli().stdout)["scopes"], [])
        self.assertFalse(self.requests())

    def test_metadata_cli_rejects_legacy_handshakes_without_fallback(self):
        host = self.host("legacy-fixture")
        self.put(host, host.context(project="alpha"), "private-key", "private body")
        self.stop()
        self.path.unlink(missing_ok=True)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(self.path))
            self.path.chmod(0o600)
            listener.listen(1)
            listener.settimeout(3)
            for command, feature in [("--memory-stats", "memory_stats_v1"),
                                     ("--memory-list", "memory_index_v1"),
                                     ("--memory-search", "memory_search_v1"),
                                     ("--memory-preview", "memory_preview_v1"),
                                     ("--memory-preview", "memory_preview_explain_v1"),
                                     ("--memory-expiring", "memory_expiring_v1"),
                                     ("--memory-set-expiry", "memory_set_expiry_v1"),
                                     ("--memory-rename", "memory_rename_v1"),
                                     ("--memory-set-kind", "memory_set_kind_v1"),
                                     ("--memory-duplicates", "memory_duplicates_v1")]:
                extra = {
                    "--memory-list": ["--zh"],
                    "--memory-search": ["--zh"],
                    "--memory-set-expiry": ["1", "--revision", "1", "--expires-in", "1d"],
                    "--memory-rename": ["1", "--revision", "1"],
                    "--memory-set-kind": ["1", "--revision", "1", "--kind", "procedure"],
                    "--memory-duplicates": ["1", "--revision", "1"],
                }.get(command, [])
                if feature == "memory_preview_explain_v1":
                    extra = ["--explain"]
                for reason in ("invalid_schema", "invalid_host_features"):
                    with self.subTest(command=command, feature=feature, reason=reason), subprocess.Popen(
                        [str(ipc.BINARY), command, *extra, "--scope", "project:alpha", "--socket", str(self.path)],
                        env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE, text=True,
                    ) as cli:
                        try:
                            if command == "--memory-search":
                                cli.stdin.write("needle\n")
                                cli.stdin.flush()
                            with listener.accept()[0] as peer, peer.makefile("rb") as stream:
                                peer.settimeout(3)
                                size = int.from_bytes(stream.read(4), "big")
                                self.assertTrue(0 < size <= ipc.MAX_FRAME)
                                hello = json.loads(stream.read(size))["body"]
                                self.assertEqual(hello["type"], "hello_with_features")
                                self.assertIn(feature, hello["features"])
                                reply = json.dumps({"type": "rejected", "reason": reason}).encode()
                                peer.sendall(len(reply).to_bytes(4, "big") + reply)
                                out, err = cli.communicate(timeout=3)
                                self.assertEqual(stream.read(1), b"")
                        finally:
                            if cli.poll() is None:
                                cli.kill()
                        # The listener remains open until exit, including any queued retry.
                        self.assertFalse(select.select([listener], [], [], 0)[0])
                        self.assertNotEqual(cli.returncode, 0)
                        self.assertEqual(out, "")
                        if command in ("--memory-list", "--memory-search"):
                            self.assertIn("升级协调器", err)
                        else:
                            self.assertIn(f"upgrade the coordinator to use {command}", err)
                        if feature == "memory_preview_explain_v1":
                            self.assertIn("--memory-preview --explain", err)
                        self.assertNotIn("[y/N]", err)
                        self.assertNotIn("New key", err)
                        self.assertNotIn("Question (", err)
                        self.assertNotIn("private", err)

    def test_duplicates_bind_scope_context_and_revision_without_sending_text(self):
        host = self.host("copies", FEATURES + ["memory_duplicates_v1"])
        context = host.context(project="alpha")
        value = "Private text\n微风"
        row = self.put(host, context, "one", value)
        self.assess(host, context, row, 803)
        self.put(host, context, "two", value)
        self.put(host, context, "different-case", value.lower())
        self.put(host, context, "more-space", value + " ")
        self.put(host, context, "elsewhere", value, scope={"kind": "global"})
        request = {
            "type": "memory_duplicates", "context": context,
            "scope": row["entry"]["scope"], "id": 1, "expected_revision": 2, "limit": 8,
        }
        host.send(request)
        page = host.until("memory_duplicates")
        self.assertEqual(page["context"], context)
        self.assertEqual(page["scope"], request["scope"])
        self.assertEqual(page["target"]["key"], "one")
        self.assertEqual(page["target"]["confidence"]["permille"], 803)
        self.assertEqual([r["key"] for r in page["entries"]], ["two"])
        self.assertIsNone(page["next_before_id"])
        for private in ("Private text", "explicit-confidence-fixture", "source", "excerpt", "value"):
            self.assertNotIn(private, json.dumps(page))
        minimal = self.host("no-weight", LEGACY + ["memory_duplicates_v1"])
        minimal.send({**request, "context": minimal.context(project="alpha")})
        self.assertIsNone(minimal.until("memory_duplicates")["target"]["confidence"])
        for options, error in [
            ({"scope": {"kind": "project", "id": "beta"}}, "memory_scope_denied"),
            ({"scope": {"kind": "global"}}, "memory_conflict"),
            ({"context": {**context, "revision": context["revision"] + 1}}, "memory_stale_context"),
            ({"expected_revision": 1}, "memory_conflict"),
            ({"id": 42}, "memory_conflict"),
        ]:
            host.send({**request, **options})
            self.assertEqual(host.until("memory_result")["status"], error)
        legacy = self.host("list-only", FEATURES + ["memory_index_v1"])
        legacy.send({**request, "context": legacy.context(project="alpha")})
        self.assertEqual(legacy.until("operation_error")["reason"], "memory_duplicates_not_negotiated")
        desktop = history_contracts.DesktopPeer(self.path, "copies-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        self.assertFalse(self.requests())

    def test_duplicates_cli_pages_across_kinds_while_paused_without_writes(self):
        host = self.host("same-content")
        ctx = host.context(project="alpha")
        scope = ["--scope", "project:alpha"]
        self.put(host, ctx, "old", "hidden-body")
        self.put(host, ctx, "target", "hidden-body")
        self.put(host, ctx, "unrelated", "not a match")
        self.put(host, ctx, "newer", "hidden-body")
        created = self.save_cli(
            ["--memory-add", *scope, "--kind", "preference"], "pref\nhidden-body\ny\n"
        )
        self.assertEqual(created.returncode, 0, created.stderr)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        db = self.profile / "memory.sqlite"
        snapshot = db.read_bytes()

        def read(*options, ident="2"):
            result = self.read_cli("--memory-duplicates", ident, *scope, "--revision", "1",
                                   "--limit", "2", *options, answer="y\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('"model_retrieval_granted": false', result.stderr)
            self.assertIn('"duplicates"', result.stderr)
            for private in ("hidden-body", "explicit-confidence-fixture", "source", "value", "excerpt"):
                self.assertNotIn(private, result.stdout + result.stderr)
            return result.stdout

        page = json.loads(read())
        self.assertTrue(page["paused"])
        self.assertEqual(page["target"]["key"], "target")
        self.assertEqual([row["id"] for row in page["entries"]], [5, 4])
        self.assertEqual(page["next_before_id"], 4)
        last = json.loads(read("--before-id", "4"))
        self.assertEqual([row["key"] for row in last["entries"]], ["old"])
        self.assertIsNone(last["next_before_id"])
        read_zh = read("--zh")
        for label in ("已暂停", "版本 1", "偏好", "本页有 2 条", "--before-id 4"):
            self.assertIn(label, read_zh)
        self.assertIn("本页没有其他", read("--zh", ident="3"))
        self.assertEqual(db.read_bytes(), snapshot)
        self.assertFalse(self.requests())

    def test_duplicates_cli_requires_explicit_target_and_current_version(self):
        host = self.host("copies-cancel")
        context = host.context(project="alpha")
        self.put(host, context, "secret-key", "private text")
        self.put(host, context, "second-key", "private text")
        base = ["--memory-duplicates", "1", "--scope", "project:alpha"]
        args = [*base, "--revision", "1"]
        for answer in ("", "n\n", "Y\n"):
            cancelled = self.read_cli(*args, answer=answer)
            self.assertEqual((cancelled.returncode, cancelled.stdout), (0, ""))
            self.assertNotIn("secret-key", cancelled.stderr)
        for invalid in [base, [*base, "--revision", "0"], [*args, "--kind", "note"],
                        [*args, "--limit", "21"], [*args, "--before-id", "0"],
                        [*args, "--revision", "1"], [*args, "--zh", "--zh"],
                        [*args, "--status", "active"], [*args, "--no-excerpt"]]:
            closed = self.read_cli(*invalid, answer="y\n")
            self.assertNotEqual(closed.returncode, 0)
            self.assertEqual(closed.stdout, "")
            self.assertNotIn("[y/N]", closed.stderr)
        first = self.read_cli(*args, "--limit", "1", answer="y\n")
        self.assertEqual(json.loads(first.stdout)["entries"][0]["key"], "second-key")
        self.put(host, context, "secret-key", "changed text", expected=1)
        stale = self.read_cli(*args, "--before-id", "2", answer="y\n")
        self.assertNotEqual(stale.returncode, 0)
        self.assertEqual(stale.stdout, "")
        self.assertIn("refresh --memory-list", stale.stderr)
        self.assertNotIn("secret-key", stale.stderr)
        self.assertFalse(self.requests())

    def test_preview_matches_authorized_question_recall_without_granting_access(self):
        self.provider([{"status": 200, "body": envelope(reply())} for _ in range(2)])
        host = self.host("preview-recall", FEATURES + ["memory_preview_v1"])
        context = host.context(project="alpha")
        scope = {"kind": "project", "id": "alpha"}
        question = "怎么测量窗口渲染延迟？"
        texts = {"render": "窗口渲染延迟基准 private-render", "window": "窗口 private-window"}
        for key, value in texts.items():
            self.put(host, context, key, value)
        other = self.put(host, context, "unrelated", "bookkeeping")
        self.assess(host, context, other, 1000)
        self.put(host, context, "foreign", question, scope={"kind": "global"})
        host.send({"type": "memory_preview", "context": context, "scope": scope, "question": question})
        preview = host.until("memory_preview")
        self.assertEqual(set(preview), {"type", "context", "scope", "as_of_ms", "selection", "entries"})
        self.assertEqual((preview["context"], preview["scope"]), (context, scope))
        self.assertEqual(preview["selection"], "matched")
        keys = [item["key"] for item in preview["entries"]]
        self.assertEqual(keys, ["render", "window"])
        for field in [question, "private-", "explicit-confidence-fixture", "source_refs", "excerpt"]:
            self.assertNotIn(field, json.dumps(preview, ensure_ascii=False))
        self.assertFalse(self.requests())
        self.assertEqual(self.ask(host, context, "before-preview-grant", question)["status"], "generated")
        self.assertEqual(self.memories_sent(), [])
        host.send({"type": "memory_use", "context": context, "scopes": [scope]})
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "after-preview-grant", question)["status"], "generated")
        self.assertEqual([row["text"] for row in self.memories_sent()], [f"{k}: {texts[k]}" for k in keys])

    def test_preview_negotiates_independently_and_respects_scope_pause_and_lock(self):
        base = self.host("no-preview", FEATURES + ["memory_search_v1", "memory_stats_v1"])
        context = base.context(project="alpha")
        row = self.put(base, context, "ranking", "private body")
        self.assess(base, context, row, 777)
        request = {"type": "memory_preview", "context": context, "question": "ranking",
                   "scope": {"kind": "project", "id": "alpha"}}
        base.send(request)
        self.assertEqual(base.until("operation_error")["reason"], "memory_preview_not_negotiated")
        host = self.host("preview-no-confidence", LEGACY + ["memory_preview_v1"])
        request["context"] = host.context(project="alpha")
        host.send(request)
        entry, = host.until("memory_preview")["entries"]
        self.assertEqual(entry["id"], row["entry"]["id"])
        self.assertIsNone(entry.get("confidence"))
        host.send({**request, "scope": {"kind": "project", "id": "beta"}})
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        host.send({**request, "context": {**request["context"], "revision": 99}})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_context")
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        host.send(request)
        self.assertEqual(host.until("memory_result")["status"], "memory_paused")
        result = self.read_cli("--memory-preview", "--scope", "project:alpha", answer="y\nranking\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("memory_paused", result.stderr)
        desktop = history_contracts.DesktopPeer(self.path, "preview-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        self.assertFalse(self.requests())

    def test_preview_cli_bounds_fallback_and_shows_candidates_before_budget(self):
        host = self.host("preview-cli")
        context = host.context(project="alpha")
        row = self.put(host, context, "large", "private-" * 1024)
        self.assess(host, context, row, 930, 86_400_000)
        for i in range(5):
            self.put(host, context, f"new-{i}", "irrelevant")
        db = self.profile / "memory.sqlite"
        snapshot = db.read_bytes()
        args = ["--memory-preview", "--scope", "project:alpha"]
        match = self.read_cli(*args, answer="y\nprivate needle\r\n")
        self.assertEqual(match.returncode, 0, match.stderr)
        self.assertEqual(match.stderr.count("[y/N]"), 1)
        self.assertIn("Question (", match.stderr)
        report = json.loads(match.stdout)
        self.assertEqual(report["selection"], "matched")
        self.assertFalse(report["context_budget_applied"])
        self.assertFalse(report["model_retrieval_granted"])
        best, = report["entries"]
        self.assertEqual((best["key"], best["confidence"]["permille"]), ("large", 930))
        fallback = self.read_cli(*args, answer="y\norchards")
        self.assertEqual(fallback.returncode, 0, fallback.stderr)
        report = json.loads(fallback.stdout)
        self.assertEqual(report["selection"], "fallback")
        self.assertEqual([item["key"] for item in report["entries"]], ["large", "new-4", "new-3", "new-2"])
        zh = self.read_cli(*args, "--zh", answer="y\norchards\n")
        self.assertEqual(zh.returncode, 0, zh.stderr)
        for label in ["未命中", "有效置信度", "large", "未调用模型"]:
            self.assertIn(label, zh.stdout)
        empty = self.read_cli("--memory-preview", "--scope", "global", answer="x" * 8192 + "\n")
        self.assertEqual(empty.returncode, 0, empty.stderr)
        self.assertNotIn("[y/N]", empty.stderr)
        self.assertEqual(json.loads(empty.stdout)["selection"], "empty")
        self.assertEqual(json.loads(empty.stdout)["entries"], [])
        for result in [match, fallback, zh, empty]:
            for private in ["needle", "orchards", "private-", "source_event_id", "source_refs",
                            "excerpt", "explicit-confidence-fixture", '"value"']:
                self.assertNotIn(private, result.stdout + result.stderr)
        self.assertEqual(db.read_bytes(), snapshot)
        self.assertFalse(self.requests())

    def test_preview_cli_requires_one_scope_confirmation_then_one_valid_line(self):
        args = ["--memory-preview", "--scope", "global"]
        for options in [args[:1], [*args, "--scope", "global"], [*args, "--limit", "3"],
                        [*args, "--zh", "--zh"], [*args, "secret"], [*args, "--no-excerpt"]]:
            result = self.read_cli(*options, answer="valid\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("Question (", result.stderr)
        for answer in ["", "  \n", "secret\0x\n", "secret" + "界" * 2730 + "\n"]:
            result = self.read_cli(*args, answer=answer)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("secret", result.stderr)
        cancelled = self.read_cli("--memory-preview", "--scope", "task:task1", answer="n\nsecret\n")
        self.assertEqual(cancelled.returncode, 0, cancelled.stderr)
        self.assertEqual(cancelled.stdout, "")
        self.assertNotIn("Question (", cancelled.stderr)
        self.assertFalse(self.requests())

    def test_preview_explain_requires_separate_negotiation_and_active_scope(self):
        features = FEATURES + ["memory_preview_v1"]
        old = self.host("preview-only", features)
        request = dict(type="memory_preview_explain", context=old.context(project="alpha"),
                       scope={"kind": "project", "id": "alpha"}, question="cargo test")
        old.send(request)
        self.assertEqual(old.until("operation_error")["reason"], "memory_preview_explain_not_negotiated")
        host = self.host("explain", features + ["memory_preview_explain_v1"])
        context = host.context(project="alpha")
        request["context"] = context
        self.put(host, context, "tests", "cargo test private-blue")
        self.put(host, context, "elsewhere", "cargo test private-red", scope={"kind": "global"})
        host.send(request)
        response = host.until("memory_preview_explained")
        self.assertEqual((response["context"], response["scope"]), (context, request["scope"]))
        self.assertEqual(response["selection"], "matched")
        candidate, = response["entries"]
        self.assertEqual(candidate["entry"]["key"], "tests")
        reason = candidate["reason"]
        self.assertEqual((reason["term_hits"], reason["phrase_hits"]), (2, 1))
        for private in ["cargo", "private-", "elsewhere", "source_event_id", "source_refs",
                        "explicit-confidence-fixture", "excerpt", "question"]:
            self.assertNotIn(private, json.dumps(response))
        host.send({**request, "type": "memory_preview"})
        plain = host.until("memory_preview")
        self.assertEqual(plain["entries"], [candidate["entry"]])
        host.send({**request, "scope": {"kind": "project", "id": "beta"}})
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        host.send({**request, "context": {**context, "revision": 99}})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_context")
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        host.send(request)
        self.assertEqual(host.until("memory_result")["status"], "memory_paused")
        desktop = history_contracts.DesktopPeer(self.path, "preview-explain-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        self.assertFalse(self.requests())

    def test_preview_explain_cli_preserves_order_reports_both_sizes_and_omits_content(self):
        host = self.host("explain-cli")
        context = host.context(project="alpha")
        values = {"full": '窗口渲染 "private"\\\n', "partial": "窗口 private", "other": "private"}
        for key, value in values.items():
            row = self.put(host, context, key, value)
            if key == "full":
                self.assess(host, context, row, 840)
        args = ["--memory-preview", "--scope", "project:alpha"]
        query = "y\n窗口渲染\n"
        db = self.profile / "memory.sqlite"
        snapshot = db.read_bytes()
        regular = self.read_cli(*args, answer=query)
        detail = self.read_cli(*args, "--explain", answer=query)
        self.assertEqual(detail.returncode, 0, detail.stderr)
        before, after = json.loads(regular.stdout), json.loads(detail.stdout)
        self.assertNotIn("budget", before)
        self.assertEqual(after["selection"], "matched")
        self.assertFalse(after["context_budget_applied"])
        self.assertFalse(after["model_retrieval_granted"])
        self.assertEqual([x["key"] for x in after["entries"]], ["full", "partial"])
        reasons = [x.pop("reason") for x in after["entries"]]
        self.assertEqual(after["entries"], before["entries"])
        self.assertEqual([(x["term_hits"], x["phrase_hits"]) for x in reasons], [(3, 2), (1, 0)])
        for row, reason in zip(after["entries"], reasons):
            text = f"{row['key']}: {values[row['key']]}"
            self.assertEqual(reason["v2_bytes"], len(text.encode()))
            self.assertGreater(reason["v1_bytes"], reason["v2_bytes"])
        self.assertEqual(after["budget"], dict(limit_bytes=4096, v1_fits=True, v2_fits=True,
                         v1_bytes=sum(r["v1_bytes"] for r in reasons), v2_bytes=sum(r["v2_bytes"] for r in reasons)))
        fallback = self.read_cli(*args, "--explain", answer="y\norchard\n")
        report = json.loads(fallback.stdout)
        self.assertEqual(report["selection"], "fallback")
        self.assertEqual(len(report["entries"]), 3)
        for item in report["entries"]:
            self.assertEqual((item["reason"]["term_hits"], item["reason"]["phrase_hits"]), (0, 0))
        empty = self.read_cli("--memory-preview", "--explain", "--scope", "global", answer="orchard")
        self.assertEqual(json.loads(empty.stdout)["budget"], dict(limit_bytes=4096, v1_fits=True,
                         v2_fits=True, v1_bytes=0, v2_bytes=0))
        zh = self.read_cli(*args, "--zh", "--explain", answer=query)
        for label in ["命中词 3 · 短语 2", "v1 ·", "v2 ·", "/4096 字节", "剩余"]:
            self.assertIn(label, zh.stdout)
        for result in [detail, fallback, empty, zh]:
            for private in ["窗口", "private", "explicit-confidence-fixture", "orchard", "source_refs", "excerpt"]:
                self.assertNotIn(private, result.stdout + result.stderr)
        for invalid in [[*args, "--explain", "--explain"], ["--memory-stats", "--scope", "global", "--explain"]]:
            result = self.read_cli(*invalid, answer=query)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("Question (", result.stderr)
        self.assertEqual(snapshot, db.read_bytes())
        self.assertFalse(self.requests())

    def test_preview_explain_predicts_plain_prompt_budget_including_escapes(self):
        self.provider([{"status": 200, "body": envelope("synthetic reply")}],
                      decision="v1", structured_outputs=False)
        host = self.host("predict-plain")
        context = host.context(project="alpha")
        scope = {"kind": "project", "id": "alpha"}
        prefix = '米 "quoted" \\\n'
        first = self.put(host, context, "needle", prefix)
        length = len(json.dumps(first["entry"], ensure_ascii=False, separators=(",", ":")).encode())
        body = prefix + "x" * (4096 - length)
        row = self.put(host, context, "needle", body, first["entry"]["revision"])
        args = ["--memory-preview", "--scope", "project:alpha", "--explain"]
        result = self.read_cli(*args, answer="y\nneedle\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        budget = json.loads(result.stdout)["budget"]
        self.assertEqual(budget["v1_bytes"], 4096)
        self.assertTrue(budget["v1_fits"])
        self.assertLess(budget["v2_bytes"], budget["v1_bytes"])
        self.assertFalse(self.requests())
        host.send({"type": "memory_use", "context": context, "scopes": [scope]})
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "plain-limit", "needle")["status"], "generated")
        self.put(host, context, "needle", body + "x", row["entry"]["revision"])
        result = self.read_cli(*args, answer="y\nneedle\n")
        budget = json.loads(result.stdout)["budget"]
        self.assertEqual(budget["v1_bytes"], 4097)
        self.assertFalse(budget["v1_fits"])
        self.assertTrue(budget["v2_fits"])
        host.send(dict(type="dialogue_start", turn_id="plain-over", context=context,
                       text="needle", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "memory_context_budget_narrow_scope")
        self.assertEqual(len(self.requests()), 1)

    def test_preview_explain_predicts_exact_decision_budget_before_dispatch(self):
        self.provider([{"status": 200, "body": envelope(reply())}])
        host = self.host("predict-budget")
        context = host.context(project="alpha")
        scope = {"kind": "project", "id": "alpha"}
        key, question = "needle", "needle"
        body = "x" * (4096 - len(key) - 2)
        row = self.put(host, context, key, body)
        args = ["--memory-preview", "--scope", "project:alpha", "--explain"]
        before = self.read_cli(*args, answer="y\nneedle\n")
        budget = json.loads(before.stdout)["budget"]
        self.assertEqual(budget["v2_bytes"], 4096)
        self.assertTrue(budget["v2_fits"])
        self.assertFalse(budget["v1_fits"])
        self.assertFalse(self.requests())
        host.send({"type": "memory_use", "context": context, "scopes": [scope]})
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "at-limit", question)["status"], "generated")
        self.assertEqual(len(self.memories_sent()[0]["text"].encode()), budget["v2_bytes"])
        self.put(host, context, key, body + "x", row["entry"]["revision"])
        over = self.read_cli(*args, answer="y\nneedle\n")
        budget = json.loads(over.stdout)["budget"]
        self.assertEqual(budget["v2_bytes"], 4097)
        self.assertFalse(budget["v2_fits"])
        zh = self.read_cli(*args, "--zh", answer="y\nneedle\n")
        self.assertIn("v2 · 4097/4096 字节 · 超出 1 字节", zh.stdout)
        host.send(dict(type="dialogue_start", turn_id="over-limit", context=context, text=question,
                       approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "memory_context_budget_narrow_scope")
        self.assertEqual(len(self.requests()), 1)

    def test_stats_use_separate_negotiation_and_disclose_only_aggregate_counts(self):
        host = self.host("stats", LEGACY + ["memory_stats_v1"])
        context = host.context(project="alpha")
        self.put(host, context, "secret-key", "private body")
        self.put(host, context, "global-key", "global body", scope={"kind": "global"})
        request = {
            "type": "memory_stats", "context": context,
            "scope": {"kind": "project", "id": "alpha"},
        }
        host.send(request)
        stats = host.until("memory_stats")
        self.assertEqual(set(stats), {
            "type", "context", "scope", "paused", "as_of_ms", "next_expiry_at", "by_kind",
        })
        self.assertEqual(stats["context"], context)
        self.assertEqual(stats["scope"], request["scope"])
        self.assertFalse(stats["paused"])
        self.assertIsNone(stats["next_expiry_at"])
        self.assertEqual(stats["by_kind"], [
            {"kind": kind, "active": int(kind == "note"), "expired": 0, "expiring_soon": 0}
            for kind in ("note", "preference", "project_knowledge", "experience", "procedure")
        ])
        for private in ["secret-key", "private body", "global-key", "source_refs",
                        "explicit-confidence-fixture", "source_event_id", "confidence"]:
            self.assertNotIn(private, json.dumps(stats))
        host.send({**request, "scope": {"kind": "project", "id": "other"}})
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        host.send({**request, "context": {**context, "revision": context["revision"] + 1}})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_context")
        legacy = self.host("no-stats", FEATURES + ["memory_index_v1", "memory_search_v1"])
        legacy.send({**request, "context": legacy.context(project="alpha")})
        self.assertEqual(legacy.until("operation_error")["reason"], "memory_stats_not_negotiated")
        desktop = history_contracts.DesktopPeer(self.path, "stats-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        locked = self.read_cli("--memory-stats", "--scope", "global")
        self.assertNotEqual(locked.returncode, 0)
        self.assertEqual(locked.stdout, "")
        self.assertFalse(self.requests())

    def test_stats_cli_reviews_one_scope_and_counts_expiry_while_paused(self):
        host = self.host("stats-overview")
        context = host.context(project="alpha")
        scope = ["--scope", "project:alpha"]
        args = ["--memory-stats", *scope]
        self.put(host, context, "private-note", "secret note")
        self.put(host, context, "private-global", "other secret", scope={"kind": "global"})
        deadlines = {}
        for kind, lifetime in [("preference", "1d"), ("experience", "10d"), ("procedure", "1s")]:
            created = self.save_cli(
                ["--memory-add", *scope, "--kind", kind, "--expires-in", lifetime],
                f"private-{kind}\nsecret {kind}\ny\n",
            )
            self.assertEqual(created.returncode, 0, created.stderr)
            deadlines[kind] = json.loads(created.stdout)["expires_at"]
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        time.sleep(max(0, deadlines["procedure"] / 1000 - time.time()) + 0.05)
        db = self.profile / "memory.sqlite"
        snapshot = db.read_bytes()
        result = self.read_cli(*args, answer="y\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('"model_retrieval_granted": false', result.stderr)
        stats = json.loads(result.stdout)
        self.assertTrue(stats["paused"])
        self.assertEqual(stats["total"], 4)
        self.assertEqual((stats["active"], stats["expired"], stats["expiring_soon"]), (3, 1, 1))
        self.assertEqual(stats["window_days"], 7)
        self.assertEqual(stats["next_expiry_at"], deadlines["preference"])
        self.assertLessEqual(deadlines["procedure"], stats["as_of_ms"])
        counts = {r["kind"]: (r["active"], r["expired"], r["expiring_soon"])
                  for r in stats["by_kind"]}
        self.assertEqual(counts, {"note": (1, 0, 0), "preference": (1, 0, 1),
                                  "project_knowledge": (0, 0, 0), "experience": (1, 0, 0),
                                  "procedure": (0, 1, 0)})
        zh = self.read_cli(*args, "--zh", answer="y\n")
        self.assertEqual(zh.returncode, 0, zh.stderr)
        for label in ["项目 alpha", "共 4 条", "模型检索已暂停", "7 天内到期 1 条", "下次到期"]:
            self.assertIn(label, zh.stdout)
        for field in ("private-", "secret", "source_event_id", "explicit-confidence-fixture"):
            self.assertNotIn(field, result.stdout + result.stderr + zh.stdout + zh.stderr)
        other = self.read_cli("--memory-stats", "--scope", "global")
        self.assertEqual(other.returncode, 0, other.stderr)
        self.assertEqual(json.loads(other.stdout)["total"], 1)
        empty = self.read_cli("--memory-stats", "--scope", "task:alpha", answer="y\n")
        self.assertEqual(empty.returncode, 0, empty.stderr)
        self.assertEqual(json.loads(empty.stdout)["total"], 0)
        for answer in ("", "n\n", "Y\n"):
            cancelled = self.read_cli(*args, answer=answer)
            self.assertEqual((cancelled.returncode, cancelled.stdout), (0, ""))
        for invalid in ([], ["--scope", "project:"], [*scope, *scope], [*scope, "--zh", "--zh"],
                        [*scope, "--limit", "5"], [*scope, "--kind", "note"]):
            closed = self.read_cli("--memory-stats", *invalid, answer="y\n")
            self.assertNotEqual(closed.returncode, 0)
            self.assertEqual(closed.stdout, "")
        self.assertEqual(db.read_bytes(), snapshot)
        self.assertFalse(self.requests())

    def test_expiring_requires_its_own_grant_and_exposes_only_scoped_metadata(self):
        host = self.host("expiry", FEATURES + ["memory_expiring_v1"])
        context = host.context(project="alpha")
        at = int(time.time() * 1000) + 86_400_000
        row = self.put(host, context, "renew", "hidden body", expires_at=at)
        self.assess(host, context, row, 870)
        self.put(host, context, "other", "global", scope={"kind": "global"}, expires_at=at)
        request = {
            "type": "memory_expiring", "context": context,
            "scope": {"kind": "project", "id": "alpha"}, "window": {"days": 7}, "limit": 1,
        }
        host.send(request)
        page = host.until("memory_expiring")
        self.assertEqual(page["context"], context)
        self.assertEqual(page["scope"], request["scope"])
        self.assertEqual(page["until_ms"] - page["as_of_ms"], 7 * 86_400_000)
        self.assertIsNone(page["next_after"])
        self.assertEqual([r["key"] for r in page["entries"]], ["renew"])
        self.assertEqual(page["entries"][0]["confidence"]["permille"], 870)
        for private in ("hidden body", "explicit-confidence-fixture", "value", "source", "other"):
            self.assertNotIn(private, json.dumps(page))
        minimal = self.host("no-confidence", LEGACY + ["memory_expiring_v1"])
        minimal.send({**request, "context": minimal.context(project="alpha")})
        self.assertIsNone(minimal.until("memory_expiring")["entries"][0]["confidence"])
        host.send({**request, "scope": {"kind": "project", "id": "other"}})
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        host.send({**request, "context": {**context, "revision": context["revision"] + 1}})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_context")
        # Even a syntactically valid cursor cannot request an unbounded horizon.
        cursor = {"id": 1, "expires_at": at, "until_ms": at + 400 * 86_400_000}
        host.send({**request, "window": {"after": cursor}})
        self.assertEqual(host.until("memory_result")["status"], "invalid_memory_expiring")
        legacy = self.host("no-expiry", FEATURES + ["memory_stats_v1"])
        legacy.send({**request, "context": legacy.context(project="alpha")})
        self.assertEqual(legacy.until("operation_error")["reason"], "memory_expiring_not_negotiated")
        desktop = history_contracts.DesktopPeer(self.path, "expiry-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        locked = self.read_cli("--memory-expiring", "--scope", "global")
        self.assertNotEqual(locked.returncode, 0)
        self.assertEqual(locked.stdout, "")
        self.assertFalse(self.requests())

    def test_expiring_cli_keeps_deadline_and_filter_across_equal_expiries(self):
        host = self.host("expiry-review")
        context = host.context(project="alpha")
        soon = int(time.time() * 1000) + 86_400_000
        scope = ["--scope", "project:alpha"]
        args = ["--memory-expiring", *scope]
        for key, expiry in (("permanent", None), ("late", soon + 8 * 86_400_000),
                            ("tied-a", soon), ("tied-b", soon), ("first", soon - 10_000)):
            self.put(host, context, key, "private note", expires_at=expiry)
        created = self.save_cli(
            ["--memory-add", *scope, "--kind", "preference", "--expires-in", "2d"],
            "pref\nprivate preference\ny\n",
        )
        self.assertEqual(created.returncode, 0, created.stderr)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        db = self.profile / "memory.sqlite"
        snapshot = db.read_bytes()

        def read(*options):
            result = self.read_cli(*args, *options, answer="y\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('"model_retrieval_granted": false', result.stderr)
            for private in ("private", "permanent", "source", "excerpt", "value"):
                self.assertNotIn(private, result.stdout + result.stderr)
            page = json.loads(result.stdout)
            self.assertTrue(page["paused"])
            return page

        first = read("--limit", "2")
        self.assertEqual([r["key"] for r in first["entries"]], ["first", "tied-a"])
        self.assertEqual(first["until_ms"] - first["as_of_ms"], 7 * 86_400_000)
        second = read("--after", first["next_after"])
        self.assertEqual(second["until_ms"], first["until_ms"])
        self.assertEqual([r["key"] for r in second["entries"]], ["tied-b", "pref"])
        self.assertIsNone(second["next_after"])
        stats = self.read_cli("--memory-stats", *scope, answer="y\n")
        self.assertEqual(json.loads(stats.stdout)["expiring_soon"], 4)
        notes = read("--kind", "note", "--days", "10", "--limit", "3")
        token = notes["next_after"]
        last = read("--kind", "note", "--after", token)
        self.assertEqual(last["until_ms"], notes["until_ms"])
        self.assertEqual([r["key"] for r in last["entries"]], ["late"])
        self.assertIsNone(last["next_after"])
        for extra in (["--after", token], ["--after", token, "--kind", "preference"],
                      ["--days", "1", "--after", token], ["--days", "0"], ["--days", "366"],
                      ["--days", "1", "--days", "2"], ["--limit", "21"], ["--after", "invalid"],
                      ["--kind", "unknown"], ["--status", "expired"]):
            denied = self.read_cli(*args, *extra, answer="y\n")
            self.assertNotEqual(denied.returncode, 0)
            self.assertEqual(denied.stdout, "")
            self.assertNotIn("[y/N]", denied.stderr)
        for answer in ("", "Y\n", "n\n"):
            declined = self.read_cli(*args, answer=answer)
            self.assertEqual((declined.returncode, declined.stdout), (0, ""))
        self.assertEqual(db.read_bytes(), snapshot)
        self.assertFalse(self.requests())

    def test_chinese_expiry_page_preserves_exact_cursor_and_utc_deadline(self):
        host = self.host("expiry-zh")
        context = host.context(project="alpha")
        at = (int(time.time()) + 3600) * 1000 + 7
        for key in ("tied-first", "tied-second"):
            self.put(host, context, key, "never print this", expires_at=at)
        args = ["--memory-expiring", "--scope", "project:alpha", "--kind", "note", "--limit", "1"]
        first = self.read_cli(*args, "--days", "1", "--zh", answer="y\n")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("tied-first", first.stdout)
        self.assertNotIn("tied-second", first.stdout)
        self.assertIn("不授权模型检索", first.stderr)
        cursor = first.stdout.split("--after ")[1].strip()
        self.assertTrue(cursor.endswith(f":{at}:1:note:project:alpha"))
        second = self.read_cli(*args, "--zh", "--after", cursor, answer="y\n")
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("tied-second", second.stdout)
        self.assertNotIn("tied-first", second.stdout)
        self.assertNotIn("--after", second.stdout)
        cutoff = first.stdout.split("到期截止 ")[1].splitlines()[0]
        self.assertIn("到期截止 " + cutoff, second.stdout)
        for page in (first, second):
            self.assertIn(time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime(at // 1000)) +
                          ".007 UTC", page.stdout)
            self.assertIn("约剩", page.stdout)
            self.assertNotIn("never print", page.stdout + page.stderr)
        for extra in (["--zh"], ["--days", "2", "--after", cursor]):
            refused = self.read_cli(*args, "--zh", *extra, answer="y\n")
            self.assertNotEqual(refused.returncode, 0)
            self.assertEqual(refused.stdout, "")
        self.assertEqual(self.requests(), [])

    def test_set_kind_negotiates_metadata_only_and_binds_the_review(self):
        host = self.host("categorize", LEGACY + ["memory_set_kind_v1"])
        ctx = host.context(project="alpha")
        row = self.put(host, ctx, "topic", "private body")
        request = {
            "type": "memory_kind_propose", "context": ctx, "scope": row["entry"]["scope"],
            "id": 1, "expected_revision": 1, "new_kind": "preference",
        }
        other = self.host("other", FEATURES + ["memory_set_expiry_v1", "memory_rename_v1"])
        alt = other.context(project="alpha")
        other.send({**request, "context": alt})
        self.assertEqual(other.until("operation_error")["reason"], "memory_set_kind_not_negotiated")
        for options, error in [
            ({"scope": {"kind": "project", "id": "beta"}}, "memory_scope_denied"),
            ({"scope": {"kind": "global"}}, "memory_conflict"),
            ({"context": {**ctx, "revision": ctx["revision"] + 1}}, "memory_stale_context"),
            ({"expected_revision": 2}, "memory_conflict"),
            ({"id": 2}, "memory_conflict"),
            ({"new_kind": "note"}, "memory_unchanged"),
        ]:
            host.send({**request, **options})
            self.assertEqual(host.until("memory_result")["status"], error)
        host.send(request)
        review = host.until("memory_kind_review")
        self.assertEqual((review["context"], review["scope"]), (ctx, request["scope"]))
        self.assertEqual((review["entry"]["kind"], review["new_kind"]), ("note", "preference"))
        self.assertIsNone(review["entry"]["confidence"])
        for field in ("value", "private body", "source", "explicit-confidence-fixture", "target"):
            self.assertNotIn(field, json.dumps(review))
        approval = {"type": "memory_approve", "context": ctx,
                    "review_id": review["review_id"], "digest": review["digest"]}
        other.send({**approval, "context": alt})
        self.assertEqual(other.until("memory_result")["status"], "memory_review_not_owned")
        host.send({**approval, "digest": "0" * 64})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_review")
        self.assertEqual(self.row(host, ctx, 1), row)
        host.send(approval)
        self.assertEqual(host.until("memory_result")["status"], "committed")
        host.send(approval)
        self.assertEqual(host.until("memory_result")["status"], "memory_review_not_owned")
        self.assertEqual(self.row(host, ctx, 1)["metadata"]["kind"], "preference")
        self.assertFalse(self.requests())

    def test_set_kind_cli_preserves_source_assessment_and_expiry_across_all_kinds(self):
        host = self.host("kind-cli")
        ctx = host.context(project="alpha")
        scope = ["--scope", "project:alpha"]
        row = self.put(host, ctx, "typed", "private body", expires_at=int(time.time() * 1000) + 86_400_000)
        row = self.assess(host, ctx, row, 870, 86_400_000)
        kinds = ["preference", "experience", "procedure", "project_knowledge", "note"]
        for revision, kind in enumerate(kinds, 2):
            args = ["--memory-set-kind", "1", *scope, "--revision", str(revision), "--kind", kind]
            result = self.save_cli(args, "y\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), {
                "status": "committed", "action": "set_kind", "id": 1, "revision": revision + 1,
                "kind": kind,
            })
            self.assertIn(f'"kind": "{row["metadata"]["kind"]}"', result.stderr)
            self.assertIn(f'"new_kind": "{kind}"', result.stderr)
            self.assertIn('"model_retrieval_granted": false', result.stderr)
            for private in ("private body", "source_event_id", "source_refs", "explicit-confidence-fixture"):
                self.assertNotIn(private, result.stderr)
            after = self.row(host, ctx, 1)
            self.assertEqual(after["entry"], {**row["entry"], "revision": revision + 1})
            self.assertEqual(after["metadata"], {
                **row["metadata"], "kind": kind, "updated_at": after["metadata"]["updated_at"],
            })
            filtered = self.read_cli("--memory-expiring", *scope, "--kind", kind, answer="y\n")
            self.assertEqual([e["id"] for e in json.loads(filtered.stdout)["entries"]], [1])
            stats = self.read_cli("--memory-stats", *scope, answer="y\n")
            active = [e["kind"] for e in json.loads(stats.stdout)["by_kind"] if e["active"]]
            self.assertEqual(active, [kind])
            row = after
        self.assertFalse(self.requests())

    def test_set_kind_cli_requires_one_explicit_kind_and_current_consent(self):
        host = self.host("kind-decline")
        ctx = host.context(project="alpha")
        row = self.put(host, ctx, "private-key", "private body")
        base = ["--memory-set-kind", "1", "--scope", "project:alpha"]
        args = [*base, "--revision", "1"]
        valid = [*args, "--kind", "procedure"]
        for invalid in [args, [*base, "--kind", "procedure"], [*args, "--kind", "bogus"],
                        [*valid, "--kind", "note"], [*valid, "--expires-in", "never"],
                        [*valid, "--multiline"], [*valid, "--revision", "1"],
                        [*args, "--kind", "note"], [*base, "--revision", "2", "--kind", "preference"]]:
            result = self.read_cli(*invalid, answer="y\n")
            self.assertNotEqual(result.returncode, 0, invalid)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("Type ", result.stderr)
            self.assertNotIn("private", result.stderr)
        for answer in ("n\n", "y\n", "y\n\n", "y\nwrong\n"):
            result = self.read_cli(*valid, answer=answer)
            self.assertEqual((result.returncode, result.stdout), (0, ""))
            self.assertNotIn("private body", result.stderr)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        paused = self.read_cli(*valid, answer="y\n")
        self.assertNotEqual(paused.returncode, 0)
        self.assertIn("memory_paused", paused.stderr)
        self.assertEqual(self.row(host, ctx, 1), row)
        self.assertFalse(self.requests())

    def test_set_kind_withdraws_on_lock_and_rejects_concurrent_reclassification(self):
        host = self.host("kind-lock", FEATURES + ["memory_set_kind_v1"])
        ctx = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "kind-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, ctx, False)
        row = self.put(host, ctx, "topic", "private body")

        def propose():
            host.send({"type": "memory_kind_propose", "context": ctx, "scope": row["entry"]["scope"],
                       "id": 1, "expected_revision": 1, "new_kind": "experience"})
            review = host.until("memory_kind_review")
            return {"id": review["review_id"], "digest": review["digest"]}

        stale = propose()
        for locked in (True, False):
            desktop.lock(locked)
            self.wait_for_lock(host, ctx, locked)
        self.assertIn(self.approve(host, ctx, stale), ("memory_review_not_owned", "memory_stale_review"))
        self.assertEqual(self.row(host, ctx, 1), row)

        def reclassify():
            self.assertEqual(self.approve(host, ctx, propose()), "committed")

        args = ["--memory-set-kind", "1", "--scope", "project:alpha", "--revision", "1", "--kind", "procedure"]
        result = self.save_cli(args, "y\n", during_review=reclassify)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("memory review expired", result.stderr)
        self.assertNotIn("private body", result.stderr)
        after = self.row(host, ctx, 1)
        self.assertEqual(after["entry"], {**row["entry"], "revision": 2})
        self.assertEqual(after["metadata"]["kind"], "experience")
        self.assertFalse(self.requests())

    def test_rename_requires_its_own_feature_scope_revision_and_review(self):
        host = self.host("rename", LEGACY + ["memory_rename_v1"])
        ctx = host.context(project="alpha")
        row = self.put(host, ctx, "before", "private body")
        entry = row["entry"]
        request = {
            "type": "memory_rename_propose", "context": ctx, "scope": entry["scope"],
            "id": entry["id"], "expected_revision": 1, "new_key": "after",
        }
        other = self.host("other", FEATURES + ["memory_set_expiry_v1", "memory_duplicates_v1"])
        alt = other.context(project="alpha")
        other.send({**request, "context": alt})
        self.assertEqual(other.until("operation_error")["reason"], "memory_rename_not_negotiated")
        for options, error in [
            ({"scope": {"kind": "project", "id": "beta"}}, "memory_scope_denied"),
            ({"scope": {"kind": "global"}}, "memory_conflict"),
            ({"context": {**ctx, "revision": ctx["revision"] + 1}}, "memory_stale_context"),
            ({"expected_revision": 2}, "memory_conflict"),
            ({"id": entry["id"] + 1}, "memory_conflict"),
            ({"new_key": "before"}, "memory_unchanged"),
        ]:
            host.send({**request, **options})
            self.assertEqual(host.until("memory_result")["status"], error)
        host.send(request)
        review = host.until("memory_rename_review")
        self.assertEqual((review["context"], review["scope"]), (ctx, entry["scope"]))
        self.assertEqual((review["entry"]["key"], review["new_key"]), ("before", "after"))
        self.assertIsNone(review["entry"]["confidence"])
        for field in ("value", "private body", "source", "explicit-confidence-fixture", "target"):
            self.assertNotIn(field, json.dumps(review))
        approval = {"type": "memory_approve", "context": ctx,
                    "review_id": review["review_id"], "digest": review["digest"]}
        other.send({**approval, "context": alt})
        self.assertEqual(other.until("memory_result")["status"], "memory_review_not_owned")
        host.send({**approval, "digest": "0" * 64})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_review")
        self.assertEqual(self.row(host, ctx, 1), row)
        host.send(approval)
        self.assertEqual(host.until("memory_result")["status"], "committed")
        host.send(approval)
        self.assertEqual(host.until("memory_result")["status"], "memory_review_not_owned")
        self.assertEqual(self.row(host, ctx, 1)["entry"], {**entry, "key": "after", "revision": 2})
        self.assertFalse(self.requests())

    def test_rename_cli_preserves_metadata_and_updates_search_in_one_scope(self):
        host = self.host("rename-cli")
        ctx = host.context(project="alpha")
        scope = ["--scope", "project:alpha"]
        added = self.save_cli(
            ["--memory-add", *scope, "--kind", "experience", "--expires-in", "2d"],
            "prior-key\nprivate experience\ny\n",
        )
        self.assertEqual(added.returncode, 0, added.stderr)
        row = self.assess(host, ctx, self.row(host, ctx, 1), 870, 86_400_000)
        self.put(host, ctx, "fresh-key", "unrelated", scope={"kind": "global"})
        args = ["--memory-rename", "1", *scope, "--revision", "2"]
        result = self.save_cli(args, "y\nfresh-key\r\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout),
                         {"status": "committed", "action": "rename", "id": 1, "revision": 3})
        for field in ('"prior-key"', '"fresh-key"', '"model_retrieval_granted": false'):
            self.assertIn(field, result.stderr)
        for private in ("private experience", "source_event_id", "source_refs", "memory-review-"):
            self.assertNotIn(private, result.stderr)
        after = self.row(host, ctx, 1)
        self.assertEqual(after["entry"], {**row["entry"], "key": "fresh-key", "revision": 3})
        self.assertEqual(after["metadata"], {**row["metadata"], "updated_at": after["metadata"]["updated_at"]})
        for key, ids in [("prior-key", []), ("fresh-key", [1])]:
            page = self.search_cli(f"{key}\ny\n", "project:alpha", "--no-excerpt")
            self.assertEqual(page.returncode, 0, page.stderr)
            self.assertEqual([r["id"] for r in json.loads(page.stdout)["entries"]], ids)
        self.assertFalse(self.requests())

    def test_rename_cli_rejects_invalid_names_collision_pause_and_missing_consent(self):
        host = self.host("rename-denied")
        ctx = host.context(project="alpha")
        row = self.put(host, ctx, "original", "private body")
        taken = self.put(host, ctx, "occupied", "private copy")
        base = ["--memory-rename", "1", "--scope", "project:alpha"]
        args = [*base, "--revision", "1"]
        for invalid in [base, [*args, "--kind", "note"], [*args, "--expires-in", "never"],
                        [*args, "--multiline"], [*args, "--revision", "1"], [*base, "--revision", "0"]]:
            result = self.read_cli(*invalid, answer="y\nfresh\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("New key", result.stderr)
        for key in ("", "not valid", "x" * 129, "键", "original", "occupied"):
            result = self.read_cli(*args, answer=f"y\n{key}\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("private", result.stderr)
            self.assertNotIn("Type ", result.stderr)
        for answer in ("n\n", "y\nfresh\n", "y\nfresh\n\n", "y\nfresh\nwrong\n"):
            result = self.read_cli(*args, answer=answer)
            self.assertEqual((result.returncode, result.stdout), (0, ""))
            self.assertNotIn("private", result.stderr)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        paused = self.read_cli(*args, answer="y\nfresh\n")
        self.assertNotEqual(paused.returncode, 0)
        self.assertIn("memory_paused", paused.stderr)
        self.assertEqual(self.row(host, ctx, 1), row)
        self.assertEqual(self.row(host, ctx, 2), taken)
        self.assertFalse(self.requests())

    def test_rename_lock_withdraws_review_and_reused_id_cannot_be_renamed(self):
        host = self.host("rename-lock", FEATURES + ["memory_rename_v1"])
        ctx = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "rename-lock-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, ctx, False)
        row = self.put(host, ctx, "before", "old-private")
        host.send({"type": "memory_rename_propose", "context": ctx, "scope": row["entry"]["scope"],
                   "id": 1, "expected_revision": 1, "new_key": "after"})
        review = host.until("memory_rename_review")
        for locked in (True, False):
            desktop.lock(locked)
            self.wait_for_lock(host, ctx, locked)
        stale = {"id": review["review_id"], "digest": review["digest"]}
        self.assertIn(self.approve(host, ctx, stale), ("memory_review_not_owned", "memory_stale_review"))
        self.assertEqual(self.row(host, ctx, 1), row)

        def replace():
            deletion = self.propose(host, ctx, {
                "operation": "delete", "id": 1, "expected_revision": 1,
            })
            self.assertEqual(self.approve(host, ctx, deletion), "committed")
            self.assertEqual(self.put(host, ctx, "before", "new-private")["entry"]["id"], 1)

        args = ["--memory-rename", "1", "--scope", "project:alpha", "--revision", "1"]
        result = self.save_cli(args, "y\nafter\n", during_review=replace)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("memory review expired", result.stderr)
        self.assertNotIn("-private", result.stderr)
        actual = self.row(host, ctx, 1)["entry"]
        self.assertEqual((actual["key"], actual["value"]), ("before", "new-private"))
        self.assertFalse(self.requests())

    def test_set_expiry_requires_own_feature_scope_and_exact_approved_review(self):
        host = self.host("expiry-writer", LEGACY + ["memory_set_expiry_v1"])
        ctx = host.context(project="alpha")
        row = self.put(host, ctx, "renew", "never forward")
        original = row["entry"]
        request = {
            "type": "memory_expiry_propose", "context": ctx, "scope": original["scope"],
            "id": original["id"], "expected_revision": 1,
            "expiry": {"at": int(time.time() * 1000) + 86_400_000},
        }
        legacy = self.host("read-expiries", FEATURES + ["memory_expiring_v1"])
        legacy.send({**request, "context": legacy.context(project="alpha")})
        self.assertEqual(legacy.until("operation_error")["reason"], "memory_set_expiry_not_negotiated")
        for options, error in [
            ({"scope": {"kind": "project", "id": "beta"}}, "memory_scope_denied"),
            ({"scope": {"kind": "global"}}, "memory_conflict"),
            ({"context": {**ctx, "revision": ctx["revision"] + 1}}, "memory_stale_context"),
            ({"expected_revision": 2}, "memory_conflict"),
            ({"id": original["id"] + 1}, "memory_conflict"),
            ({"expiry": {"at": 1}}, "memory_expiry_passed"),
            ({"expiry": "never"}, "memory_unchanged"),
        ]:
            host.send({**request, **options})
            self.assertEqual(host.until("memory_result")["status"], error)
        host.send(request)
        review = host.until("memory_expiry_review")
        self.assertEqual(review["entry"]["key"], "renew")
        self.assertEqual(review["expiry"], request["expiry"])
        self.assertEqual(review["context"], ctx)
        self.assertEqual(review["scope"], original["scope"])
        self.assertEqual(review["entry"]["revision"], 1)
        self.assertIsNone(review["entry"]["expires_at"])
        self.assertIsNone(review["entry"]["confidence"])
        for field in ("value", "never forward", "source", "explicit-confidence-fixture", "target"):
            self.assertNotIn(field, json.dumps(review))
        approval = {"type": "memory_approve", "context": ctx,
                    "review_id": review["review_id"], "digest": review["digest"]}
        other = self.host("wrong-writer", FEATURES + ["memory_set_expiry_v1"])
        other.send({**approval, "context": other.context(project="alpha")})
        self.assertEqual(other.until("memory_result")["status"], "memory_review_not_owned")
        host.send({**approval, "digest": "0" * 64})
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_review")
        self.assertEqual(self.row(host, ctx, original["id"]), row)
        host.send(approval)
        self.assertEqual(host.until("memory_result")["status"], "committed")
        host.send(approval)
        self.assertEqual(host.until("memory_result")["status"], "memory_review_not_owned")
        self.assertEqual(self.row(host, ctx, original["id"])["entry"],
                         {**original, "revision": 2, "expires_at": request["expiry"]["at"]})
        self.assertFalse(self.requests())

    def test_set_expiry_lock_withdraws_ipc_review_even_after_unlock(self):
        host = self.host("expiry-lock", FEATURES + ["memory_set_expiry_v1"])
        ctx = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "expiry-lock-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, ctx, False)
        row = self.put(host, ctx, "renew", "unchanged")
        entry = row["entry"]
        request = {
            "type": "memory_expiry_propose", "context": ctx, "scope": entry["scope"],
            "id": entry["id"], "expected_revision": entry["revision"],
            "expiry": {"at": int(time.time() * 1000) + 86_400_000},
        }

        def approval():
            host.send(request)
            review = host.until("memory_expiry_review")
            return {"id": review["review_id"], "digest": review["digest"]}

        stale = approval()
        for locked in (True, False):
            desktop.lock(locked)
            self.wait_for_lock(host, ctx, locked)
        self.assertIn(
            self.approve(host, ctx, stale), ("memory_review_not_owned", "memory_stale_review")
        )
        self.assertEqual(self.row(host, ctx, entry["id"]), row)
        self.assertEqual(self.approve(host, ctx, approval()), "committed")
        self.assertEqual(
            self.row(host, ctx, entry["id"])["entry"]["expires_at"], request["expiry"]["at"]
        )
        self.assertFalse(self.requests())

    def test_set_expiry_cli_reactivates_keeps_confidence_and_can_remove_deadline(self):
        host = self.host("renew-cli")
        ctx = host.context(project="alpha")
        scope = ["--scope", "project:alpha"]
        added = self.save_cli(
            ["--memory-add", *scope, "--kind", "experience", "--expires-in", "2d"],
            "renew-key\nprivate experience\ny\n",
        )
        self.assertEqual(added.returncode, 0, added.stderr)
        row = self.assess(host, ctx, self.row(host, ctx, 1), 910, 86_400_000)
        args = ["--memory-set-expiry", "1", *scope, "--expires-in"]
        for revision, duration in [(2, "2s"), (3, "3d"), (4, "never")]:
            start = int(time.time() * 1000)
            result = self.save_cli([*args, duration, "--revision", str(revision)], "y\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('"model_retrieval_granted": false', result.stderr)
            self.assertIn('"renew-key"', result.stderr)
            self.assertIn('"reactivate_expired_entry": ' + str(revision == 3).lower(), result.stderr)
            self.assertIn('"remove_deadline": ' + str(duration == "never").lower(), result.stderr)
            for private in ("private experience", "source_event_id", "source_refs", "memory-review-"):
                self.assertNotIn(private, result.stdout + result.stderr)
            receipt = json.loads(result.stdout)
            end = receipt["expires_at"]
            self.assertEqual(receipt, {"action": "set_expiry", "status": "committed",
                                       "id": 1, "revision": revision + 1, "expires_at": end})
            after = self.row(host, ctx, 1)
            self.assertEqual(after["entry"], {**row["entry"], "revision": revision + 1, "expires_at": end})
            self.assertEqual(after["metadata"], {**row["metadata"], "updated_at": after["metadata"]["updated_at"]})
            self.assertGreaterEqual(after["metadata"]["updated_at"], start)
            if duration == "never":
                self.assertIsNone(end)
            else:
                delta = 2000 if duration == "2s" else 3 * 86_400_000
                self.assertLessEqual(start + delta, end)
                self.assertLessEqual(end, int(time.time() * 1000) + delta)
            if duration == "2s":
                time.sleep(max(0, end / 1000 - time.time()) + 0.05)
            upcoming = self.read_cli("--memory-expiring", *scope, answer="y\n")
            self.assertEqual(upcoming.returncode, 0, upcoming.stderr)
            self.assertEqual([e["id"] for e in json.loads(upcoming.stdout)["entries"]],
                             [1] if duration == "3d" else [])
        self.assertFalse(self.requests())

    def test_set_expiry_cli_rejects_invalid_stale_unconfirmed_or_paused_changes(self):
        host = self.host("expiry-decline")
        ctx = host.context(project="alpha")
        row = self.put(host, ctx, "original", "hidden-value")
        base = ["--memory-set-expiry", "1", "--scope", "project:alpha"]
        args = [*base, "--revision", "1"]
        valid = [*args, "--expires-in", "3d"]
        for invalid in [args, [*base, "--expires-in", "1d"], [*valid, "--kind", "note"],
                        [*valid, "--multiline"], [*valid, "--revision", "1"],
                        [*valid, "--expires-in", "never"], [*args, "--expires-in", "never"],
                        [*args, "--expires-in", "0s"], [*args, "--expires-in", "forever"],
                        [*base, "--revision", "2", "--expires-in", "1d"],
                        ["--memory-set-expiry", "1", "--scope", "global", *valid[4:]]]:
            result = self.read_cli(*invalid, answer="y\ny\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("hidden-value", result.stderr)
            self.assertNotIn("Type ", result.stderr)
        for answer in ("n\n", "y\n", "y\ny\n", "y\n\n"):
            result = self.read_cli(*valid, answer=answer)
            self.assertEqual((result.returncode, result.stdout), (0, ""))
            self.assertNotIn("hidden-value", result.stderr)
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        paused = self.read_cli(*valid, answer="y\n")
        self.assertNotEqual(paused.returncode, 0)
        self.assertIn("memory_paused", paused.stderr)
        self.assertEqual(paused.stdout, "")
        self.assertEqual(self.row(host, ctx, 1), row)
        self.assertFalse(self.requests())

    def test_set_expiry_rechecks_lock_elapsed_deadline_and_reused_id(self):
        host = self.host("expiry-race")
        ctx = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "expiry-race-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, ctx, False)
        row = self.put(host, ctx, "same", "old-private")
        args = ["--memory-set-expiry", "1", "--scope", "project:alpha", "--revision", "1", "--expires-in"]

        def lock():
            for locked in (True, False):
                desktop.lock(locked)
                self.wait_for_lock(host, ctx, locked)

        def replace():
            deletion = self.propose(host, ctx, {
                "operation": "delete", "id": 1, "expected_revision": 1,
            })
            self.assertEqual(self.approve(host, ctx, deletion), "committed")
            self.assertEqual(self.put(host, ctx, "same", "new-private")["entry"]["id"], 1)

        for event, duration, error in [(lock, "1d", "desktop_locked_or_unknown"),
                                       (lambda: time.sleep(1.1), "1s", "expiry passed"),
                                       (replace, "1d", "memory review expired")]:
            result = self.save_cli([*args, duration], "y\n", during_review=event)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertIn(error, result.stderr)
            self.assertNotIn("-private", result.stderr)
            actual = self.row(host, ctx, 1)
            if event != replace:
                self.assertEqual(actual, row)
            else:
                self.assertEqual(actual["entry"]["value"], "new-private")
                self.assertIsNone(actual["entry"]["expires_at"])
                self.assertEqual(actual["entry"]["revision"], 1)
        self.assertFalse(self.requests())

    def test_index_is_negotiated_scoped_batched_and_body_free(self):
        host = self.host("index", FEATURES + ["memory_index_v1"])
        context = host.context(project="alpha")
        for key in ("one", "two", "three"):
            self.put(host, context, key, "private-body")
        request = {
            "type": "memory_index", "context": context, "scope": {"kind": "project", "id": "alpha"},
            "before_id": None, "limit": 2, "kind": None, "expired": False,
        }
        host.send(request)
        page = host.until("memory_index")
        self.assertEqual([r["key"] for r in page["entries"]], ["three", "two"])
        self.assertEqual(page["next_before_id"], 2)
        for private in ["private-body", "explicit-confidence-fixture", "source_refs", "value"]:
            self.assertNotIn(private, json.dumps(page))
        host.send({**request, "scope": {"kind": "project", "id": "other"}})
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        legacy = self.host("no-index")
        legacy.send({**request, "context": legacy.context(project="alpha")})
        self.assertEqual(legacy.until("operation_error")["reason"], "memory_index_not_negotiated")
        desktop = history_contracts.DesktopPeer(self.path, "index-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        locked = self.read_cli("--memory-list", "--scope", "project:alpha", answer="y\n")
        self.assertNotEqual(locked.returncode, 0)
        self.assertEqual(locked.stdout, "")
        self.assertFalse(self.requests())

    def test_list_filters_and_deleting_one_expired_entry_while_paused(self):
        host = self.host("expiration")
        context = host.context(project="alpha")
        other = self.put(host, context, "keep", "unchanged")
        scope = ["--scope", "project:alpha"]
        created = self.save_cli(
            ["--memory-add", *scope, "--kind", "procedure", "--expires-in", "1s"],
            "instructions\nprivate-body\ny\n",
        )
        self.assertEqual(created.returncode, 0, created.stderr)
        deadline = json.loads(created.stdout)["expires_at"]
        self.put(host, context, "later", "another-secret")
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        time.sleep(max(0, deadline / 1000 - time.time()) + 0.05)
        base = ["--memory-list", *scope]
        expired = self.read_cli(*base, "--status", "expired", "--kind", "procedure", answer="y\n")
        self.assertEqual(expired.returncode, 0, expired.stderr)
        [row] = json.loads(expired.stdout)["entries"]
        self.assertEqual(row["key"], "instructions")
        self.assertTrue(row["expired"])
        active = self.read_cli(*base, "--status", "active", "--kind", "note", answer="y\n")
        self.assertEqual([r["key"] for r in json.loads(active.stdout)["entries"]], ["later", "keep"])
        for flags in [["--status", "unknown"], ["--kind", "bad"],
                      ["--kind", "note"] * 2, ["--status", "active"] * 2]:
            bad = self.read_cli(*base, *flags, answer="y\n")
            self.assertNotEqual(bad.returncode, 0)
            self.assertEqual(bad.stdout, "")
        args = ["--memory-delete", str(row["id"]), *scope, "--revision", str(row["revision"])]
        result = self.save_cli(args, "y\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('"action": "delete_permanently"', result.stderr)
        self.assertIn("instructions", result.stderr)
        self.assertEqual(json.loads(result.stdout), {
            "id": row["id"], "revision": row["revision"], "action": "delete", "status": "committed",
        })
        for private in ["private-body", "another-secret", "source_event_id", "source_refs"]:
            self.assertNotIn(private, result.stderr + result.stdout + expired.stdout)
        page = json.loads(self.read_cli(*base, answer="y\n").stdout)
        self.assertTrue(page["paused"])
        self.assertEqual([r["key"] for r in page["entries"]], ["later", "keep"])
        self.assertEqual(self.row(host, context, 1), other)
        self.assertFalse(self.requests())

    def test_delete_cli_rejects_invalid_requests_and_never_assumes_approval(self):
        host = self.host("delete-decline")
        context = host.context(project="alpha")
        row = self.put(host, context, "key", "private-body")
        base = ["--memory-delete", "1", "--scope", "project:alpha"]
        args = [*base, "--revision", "1"]
        for invalid in [base, [*base, "--revision", "2"], [*args, "--revision", "1"],
                        [*args, "--multiline"], [*args, "--expires-in", "never"],
                        [*args, "--kind", "note"], ["--memory-delete", "2", *args[2:]],
                        ["--memory-delete", "1", "--scope", "global", "--revision", "1"]]:
            result = self.read_cli(*invalid, answer="y\ny\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("private-body", result.stderr)
        for answer in ["n\n", "y\n", "y\n\n", "y\ny\n", "y\nwrong\n"]:
            result = self.read_cli(*args, answer=answer)
            self.assertEqual((result.returncode, result.stdout), (0, ""))
            self.assertNotIn("private-body", result.stderr)
        self.assertEqual(self.row(host, context, 1), row)
        self.assertFalse(self.requests())

    def test_delete_cli_rechecks_lock_and_id_reuse_after_confirmation(self):
        host = self.host("delete-race")
        context = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "delete-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")
        desktop.lock(False)
        self.wait_for_lock(host, context, False)
        self.put(host, context, "same-key", "private-original")
        args = ["--memory-delete", "1", "--revision", "1", "--scope", "project:alpha"]

        def lock():
            desktop.lock(True)
            self.wait_for_lock(host, context, True)
            desktop.lock(False)
            self.wait_for_lock(host, context, False)

        def replace():
            review = self.propose(host, context, {"operation": "delete", "id": 1, "expected_revision": 1})
            self.assertEqual(self.approve(host, context, review), "committed")
            self.put(host, context, "same-key", "private-replacement")

        for event, message, expected in [
            (lock, "desktop_locked_or_unknown", "private-original"),
            (replace, "missing or changed", "private-replacement"),
        ]:
            result = self.save_cli(args, "y\n", during_review=event)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertIn(message, result.stderr)
            self.assertNotIn("private-", result.stderr)
            self.assertEqual(self.row(host, context, 1)["entry"]["value"], expected)
        self.assertFalse(self.requests())

    def test_list_cli_pages_keys_and_metadata_without_printing_values(self):
        args = ["--memory-list", "--scope", "project:alpha"]
        empty = self.read_cli(*args, answer="y\n")
        self.assertEqual(empty.returncode, 0, empty.stderr)
        self.assertEqual(json.loads(empty.stdout)["entries"], [])
        host = self.host("list-cli")
        context = host.context(project="alpha")
        first = self.put(host, context, "first", "first-secret")
        last = self.put(host, context, "second", "second-secret")
        last = self.assess(host, context, last, 875)
        self.put(host, context, "elsewhere", "other-secret", scope={"kind": "global"})
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        db = self.profile / "memory.sqlite"
        before = db.read_bytes()
        result = self.read_cli(*args, "--limit", "1", answer="y\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('"action": "list"', result.stderr)
        self.assertIn('"model_retrieval_granted": false', result.stderr)
        page = json.loads(result.stdout)
        self.assertTrue(page["paused"])
        [row] = page["entries"]
        self.assertEqual(row["id"], page["next_before_id"])
        self.assertEqual(row["key"], "second")
        self.assertEqual(row["revision"], last["entry"]["revision"])
        self.assertEqual(row["confidence"]["permille"], 875)
        self.assertEqual(row["created_at"], last["entry"]["created_at"])
        self.assertEqual(row["updated_at"], last["metadata"]["updated_at"])
        self.assertFalse(row["expired"])
        self.assertIsNone(row["expires_at"])
        rest = self.read_cli(*args, "--before-id", str(row["id"]), answer="y\n")
        self.assertEqual(rest.returncode, 0, rest.stderr)
        page = json.loads(rest.stdout)
        self.assertIsNone(page["next_before_id"])
        [row] = page["entries"]
        self.assertEqual(row["id"], first["entry"]["id"])
        for report in [result, rest]:
            for private in ["secret", "elsewhere", "source_event_id", "source_refs",
                            "explicit-confidence-fixture", '"value"', "excerpt"]:
                self.assertNotIn(private, report.stdout + report.stderr)
        declined = self.read_cli(*args, answer="n\n")
        self.assertEqual((declined.returncode, declined.stdout), (0, ""))
        self.assertEqual(db.read_bytes(), before)
        self.assertFalse(self.requests())

    def test_show_cli_requires_the_exact_entry_and_a_separate_value_review(self):
        host = self.host("show-cli")
        context = host.context(project="alpha")
        text = "full-value\u202e" + "正文" * 128 + "\n尾部"
        note = self.put(host, context, "show-key", text)["entry"]
        other = self.put(host, context, "different", "global-secret",
                         scope={"kind": "global"})["entry"]
        args = ["--memory-show", str(note["id"]), "--scope", "project:alpha"]
        for answer in ["n\n", "y\n", "y\nn\n"]:
            declined = self.read_cli(*args, answer=answer)
            self.assertEqual((declined.returncode, declined.stdout), (0, ""))
            self.assertNotIn("full-value", declined.stderr)
        shown = self.read_cli(*args, "--revision", str(note["revision"]), answer="y\ny\n")
        self.assertEqual(shown.returncode, 0, shown.stderr)
        self.assertEqual(shown.stderr.count("[y/N]"), 2)
        self.assertIn('"action": "show_full_value"', shown.stderr)
        self.assertIn("show-key", shown.stderr)
        self.assertNotIn("full-value", shown.stderr)
        self.assertNotIn("\u202e", shown.stdout)
        self.assertNotIn("explicit-confidence-fixture", shown.stdout + shown.stderr)
        self.assertNotIn("global-secret", shown.stdout + shown.stderr)
        report = json.loads(shown.stdout)
        self.assertEqual(report["entry"]["value"], text)
        self.assertEqual(report["scope"], note["scope"])
        self.assertFalse(report["paused"])
        global_args = ["--memory-show", str(other["id"]), "--scope", "global"]
        declined = self.read_cli(*global_args, answer="n\n")
        self.assertEqual((declined.returncode, declined.stdout), (0, ""))
        self.assertNotIn("global-secret", declined.stderr)
        shown = self.read_cli(*global_args, answer="y\n")
        self.assertEqual(json.loads(shown.stdout)["entry"]["value"], "global-secret")
        self.assertEqual(shown.stderr.count("[y/N]"), 1)
        for invalid in [
            [*args, "--revision", "2"], [*args, "--revision", "0"],
            [*args, "--revision", "1", "--revision", "1"], [*args, "--limit", "1"],
            [*args, "--before-id", "1"], ["--memory-show", "0", "--scope", "global"],
            ["--memory-list", "--scope", "global", "--revision", "1"],
            ["--memory-list", "--scope", "global", "--limit", "21"],
            ["--memory-show", str(other["id"]), "--scope", "project:alpha"],
            ["--memory-show", str(2**63 - 1), "--scope", "project:alpha"],
        ]:
            result = self.read_cli(*invalid, answer="y\ny\n")
            self.assertNotEqual(result.returncode, 0, invalid)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("show-key", result.stderr)
            self.assertNotIn("global-secret", result.stderr)
        self.assertFalse(self.requests())

    def wait_for_lock(self, host, context, locked):
        # Each history request has a fresh ID. A withdrawal alone may refer
        # to the initial unknown state when the desktop first connected.
        expected = "desktop_locked_or_unknown" if locked else "ok"
        deadline = time.monotonic() + 3
        while host.history(context, "context")["status"] != expected:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.01)

    def test_show_cli_rechecks_edits_reused_ids_and_lock_during_confirmation(self):
        host = self.host("show-race")
        context = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "show-desktop")
        self.peers.append(desktop)
        host.until("dialogue_history_withdrawn")  # desktop initially unknown
        desktop.lock(False)
        self.wait_for_lock(host, context, False)
        row = self.put(host, context, "race-key", "secret-original")["entry"]
        entry_id = row["id"]
        for event in ["reuse", "edit", "lock"]:
            with subprocess.Popen(
                [str(ipc.BINARY), "--memory-show", str(entry_id), "--scope", "project:alpha"],
                env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ) as cli:
                cli.stdin.write(b"y\n")
                cli.stdin.flush()
                prompts = b""
                while prompts.count(b"[y/N] ") < 2:
                    self.assertTrue(select.select([cli.stderr], [], [], 3)[0])
                    chunk = os.read(cli.stderr.fileno(), 4096)
                    self.assertTrue(chunk)
                    prompts += chunk
                self.assertNotIn(b"secret-", prompts)
                if event == "reuse":
                    review = self.propose(host, context, {
                        "operation": "delete", "id": entry_id, "expected_revision": 1,
                    })
                    self.assertEqual(self.approve(host, context, review), "committed")
                    row = self.put(host, context, "race-key", "secret-reused")["entry"]
                    self.assertEqual((row["id"], row["revision"]), (entry_id, 1))
                elif event == "edit":
                    self.put(host, context, "race-key", "secret-edited", expected=1)
                else:
                    desktop.lock(True)
                    self.wait_for_lock(host, context, True)
                    host.until("dialogue_history_withdrawn")
                    desktop.lock(False)
                    self.wait_for_lock(host, context, False)
                out, err = cli.communicate(b"y\n", timeout=5)
                self.assertNotEqual(cli.returncode, 0, event)
                self.assertEqual(out, b"")
                self.assertNotIn(b"secret-", err)
                if event == "lock":
                    self.assertIn(b"desktop_locked_or_unknown", err)
                else:
                    self.assertIn(b"missing or changed", err)
        self.assertFalse(self.requests())

    def test_search_pages_negotiate_excerpts_and_never_forward_source_data(self):
        host = self.host("search-index", FEATURES + ["memory_search_v1"])
        context = host.context(project="alpha")
        self.put(host, context, "rust-build", "key-only private")
        note = self.put(host, context, "guide", "private-prefix" + "前" * 80 + "RuSt" + "后" * 80)
        self.assess(host, context, note, 775)
        self.put(host, context, "rust-all", "also rust")
        request = {
            "type": "memory_search", "context": context,
            "scope": {"kind": "project", "id": "alpha"},
            "query": "Rust", "limit": 2, "kind": "note", "expired": False,
            "include_excerpt": False,
        }
        host.send(request)
        page = host.until("memory_search")
        self.assertEqual(page["next_before_id"], 2)
        newest, middle = page["entries"]
        self.assertTrue(newest["key_match"] and newest["value_match"])
        self.assertFalse(middle["key_match"])
        self.assertTrue(middle["value_match"])
        self.assertEqual(middle["entry"]["confidence"]["permille"], 775)
        for private in ["excerpt", "private-prefix", "also rust", '"value"', "source_refs",
                        "source_event_id", "explicit-confidence-fixture", '"query"']:
            self.assertNotIn(private, json.dumps(page))
        host.send({**request, "include_excerpt": True, "before_id": 3})
        page = host.until("memory_search")
        self.assertIsNone(page["next_before_id"])
        middle, first = page["entries"]
        self.assertEqual(middle["excerpt"], "…" + "前" * 32 + "RuSt" + "后" * 32 + "…")
        self.assertTrue(first["key_match"])
        self.assertFalse(first["value_match"])
        self.assertNotIn("private-prefix", json.dumps(page))
        host.send({**request, "scope": {"kind": "project", "id": "elsewhere"}})
        self.assertEqual(host.until("memory_result")["status"], "memory_scope_denied")
        legacy = self.host("no-search", FEATURES + ["memory_index_v1"])
        legacy.send({**request, "context": legacy.context(project="alpha")})
        self.assertEqual(legacy.until("operation_error")["reason"], "memory_search_not_negotiated")
        desktop = history_contracts.DesktopPeer(self.path, "search-page-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(request)
        self.assertEqual(host.until("operation_error")["reason"], "desktop_locked_or_unknown")
        self.assertFalse(self.requests())

    def test_filtered_search_cli_suppresses_excerpts_and_keeps_only_matching_cursors(self):
        host = self.host("search-filter")
        context = host.context(project="alpha")
        self.put(host, context, "first", "private needle")
        created = self.save_cli(
            ["--memory-add", "--scope", "project:alpha", "--kind", "preference"],
            "middle\nprivate NEEdle\ny\n",
        )
        self.assertEqual(created.returncode, 0, created.stderr)
        self.put(host, context, "third", "irrelevant")
        self.put(host, context, "needle", "key only")
        self.put(host, context, "unrelated", "private needle", scope={"kind": "global"})
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        args = ["--kind", "note", "--status", "active", "--no-excerpt", "--limit", "1"]
        result = self.search_cli("needle\ny\n", "project:alpha", *args)
        self.assertEqual(result.returncode, 0, result.stderr)
        page = json.loads(result.stdout)
        self.assertTrue(page["paused"])
        self.assertEqual(page["next_before_id"], 4)
        self.assertEqual(page["entries"][0]["matched_fields"], ["key"])
        rest = self.search_cli("needle\ny\n", "project:alpha", *args, "--before-id", "4")
        self.assertEqual(rest.returncode, 0, rest.stderr)
        page = json.loads(rest.stdout)
        self.assertIsNone(page["next_before_id"])
        [entry] = page["entries"]
        self.assertEqual((entry["key"], entry["matched_fields"]), ("first", ["value"]))
        for output in [result, rest]:
            for private in ["excerpt", "private", "key only", "middle", "unrelated"]:
                self.assertNotIn(private, output.stdout + output.stderr)
        typed = self.search_cli("needle\ny\n", "project:alpha", "--kind", "preference")
        self.assertEqual(typed.returncode, 0, typed.stderr)
        self.assertEqual(json.loads(typed.stdout)["entries"][0]["excerpt"], "private NEEdle")
        expired = self.search_cli("needle\ny\n", "project:alpha", "--status", "expired")
        self.assertEqual(expired.returncode, 0, expired.stderr)
        self.assertEqual(json.loads(expired.stdout)["entries"], [])
        for options in [["--no-excerpt"] * 2, ["--kind", "bogus"], ["--status", "unknown"],
                        ["--kind", "note"] * 2, ["--status", "active"] * 2]:
            invalid = self.search_cli("needle\ny\n", "project:alpha", *options)
            self.assertNotEqual(invalid.returncode, 0)
            self.assertEqual(invalid.stdout, "")
        for cmd in [["--memory-show", "1"], ["--memory-list"]]:
            invalid = self.read_cli(*cmd, "--scope", "global", "--no-excerpt")
            self.assertNotEqual(invalid.returncode, 0)
        self.assertFalse(self.requests())

    def test_chinese_memory_views_preserve_filters_consent_and_excerpt_controls(self):
        host = self.host("index-zh")
        context = host.context(project="alpha")
        self.put(host, context, "rust-key", "key only body")
        self.put(host, context, "both-rust", "Rust secret")
        hit = self.put(host, context, "guide", "私密 Rust \u202e\nsuffix")
        self.assess(host, context, hit, 875)
        self.put(host, context, "elsewhere", "Rust cross scope", scope={"kind": "global"})
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        db = self.profile / "memory.sqlite"
        saved = db.read_bytes()
        options = ["--zh", "--scope", "project:alpha", "--kind", "note", "--status", "active"]
        for mode, answer in (("--memory-search", "RuSt\ny\n"), ("--memory-list", "y\n")):
            args = [mode, *options, "--limit", "2"]
            first = self.read_cli(*args, answer=answer)
            self.assertEqual(first.returncode, 0, first.stderr)
            self.assertIn("不授权模型检索", first.stderr)
            self.assertEqual(first.stderr.count("[y/N]"), 1)
            self.assertIn("模型检索已暂停", first.stdout)
            self.assertIn("评定置信度 875‰", first.stdout)
            self.assertIn("--before-id 2", first.stdout)
            self.assertLess(first.stdout.index("guide · ID 3"), first.stdout.index("both-rust · ID 2"))
            last = self.read_cli(*args, "--before-id", "2", answer=answer)
            self.assertEqual(last.returncode, 0, last.stderr)
            self.assertIn("rust-key · ID 1", last.stdout)
            self.assertNotIn("--before-id", last.stdout)
            for page in (first, last):
                for private in ("cross scope", "explicit-confidence-fixture", "elsewhere", "RuSt"):
                    self.assertNotIn(private, page.stdout + page.stderr)
            if mode == "--memory-list":
                self.assertNotIn("私密", first.stdout)
                self.assertNotIn("key only body", last.stdout)
            else:
                self.assertIn("命中正文", first.stdout)
                self.assertIn("命中键名和正文", first.stdout)
                self.assertIn("命中键名", last.stdout)
                self.assertNotIn("\u202e", first.stdout)
                self.assertIn("\\u202e\\nsuffix", first.stdout)
                quiet = self.read_cli(*args, "--no-excerpt", answer=answer)
                self.assertEqual(quiet.returncode, 0, quiet.stderr)
                self.assertIn("命中正文", quiet.stdout)
                for private in ("私密", "secret", "摘录"):
                    self.assertNotIn(private, quiet.stdout + quiet.stderr)
            refused = self.read_cli(*args, "--zh", answer=answer)
            self.assertNotEqual(refused.returncode, 0)
            self.assertEqual(refused.stdout, "")
            cancelled = self.read_cli(*args, answer=answer.replace("y\n", "n\n"))
            self.assertEqual((cancelled.returncode, cancelled.stdout), (0, ""))
        self.assertEqual(db.read_bytes(), saved)
        self.assertEqual(self.requests(), [])

    def test_search_cli_reviews_one_scope_pages_and_limits_visible_text(self):
        host = self.host("search-cli-observer")
        context = host.context(project="alpha", task="alpha")
        first = self.put(host, context, "rust-clone", "仅键名匹配" * 40)
        second = self.put(host, context, "rust-build", "Use RUST 编译")
        text = "omit-prefix" + "前" * 70 + "Rust 编译\u202e%_" + "后" * 70 + "omit-suffix"
        last = self.put(host, context, "guide", text)
        self.assess(host, context, last, 875)
        self.put(host, context, "public", "rust global", scope={"kind": "global"})
        self.put(
            host, context, "local", "rust task", scope={"kind": "task", "id": "alpha"}
        )
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        db = self.profile / "memory.sqlite"
        before = db.read_bytes()
        found = self.search_cli("RuSt\ny\n", "project:alpha", "--limit", "2")
        self.assertEqual(found.returncode, 0, found.stderr)
        self.assertIn('"model_retrieval_granted": false', found.stderr)
        self.assertNotIn("RuSt", found.stderr)
        self.assertNotIn("\u202e", found.stdout)
        self.assertIn("\\u202e", found.stdout)
        for omitted in ["omit-prefix", "omit-suffix", "explicit-confidence-fixture"]:
            self.assertNotIn(omitted, found.stdout)
        page = json.loads(found.stdout)
        self.assertEqual(page["scope"], {"kind": "project", "id": "alpha"})
        self.assertTrue(page["paused"])
        newer, older = page["entries"]
        self.assertEqual(newer["id"], last["entry"]["id"])
        self.assertEqual(newer["matched_fields"], ["value"])
        self.assertEqual((newer["kind"], newer["origin"]), ("note", "user"))
        self.assertEqual(newer["confidence"]["permille"], 875)
        self.assertFalse(newer["expired"])
        self.assertEqual(
            newer["excerpt"], "…" + "前" * 32 + "Rust 编译\u202e%_" + "后" * 26 + "…"
        )
        self.assertEqual(older["matched_fields"], ["key", "value"])
        self.assertEqual(page["next_before_id"], second["entry"]["id"])
        rest = self.search_cli(
            "rust\ny\n", "project:alpha", "--before-id", str(page["next_before_id"])
        )
        self.assertEqual(rest.returncode, 0, rest.stderr)
        page = json.loads(rest.stdout)
        self.assertIsNone(page["next_before_id"])
        [result] = page["entries"]
        self.assertEqual(result["id"], first["entry"]["id"])
        self.assertEqual(result["matched_fields"], ["key"])
        self.assertEqual(len(result["excerpt"]), 65)
        literal = self.search_cli("编译\u202e%_\ny\n")
        self.assertEqual(len(json.loads(literal.stdout)["entries"]), 1)
        for scope, phrase, expected in [
            ("global", "rust", ["rust global"]),
            ("project:other", "rust\ny\n", []),
            ("task:alpha", "rust\ny\n", ["rust task"]),
        ]:
            result = self.search_cli(phrase, scope)
            self.assertEqual(result.returncode, 0, result.stderr)
            page = json.loads(result.stdout)
            self.assertEqual([r["excerpt"] for r in page["entries"]], expected)
            self.assertIsNone(page["next_before_id"])
        self.assertEqual(db.read_bytes(), before)
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "scope_isolation": True,
                "paused_search": True,
                "database_unchanged": True,
                "provider_requests": 0,
            }
        )

    def test_search_cli_fails_closed_on_invalid_input_decline_and_desktop_lock(self):
        host = self.host("search-cli-locked")
        context = host.context(project="alpha")
        self.put(host, context, "local", "private-needle")
        for answer in ["n\n", "", "y" + " " * 4096]:
            declined = self.search_cli("private-needle\n" + answer)
            self.assertEqual(declined.returncode, 0)
            self.assertEqual(declined.stdout, "")
            self.assertNotIn("private-needle", declined.stderr)
        for args in [
            ("",),
            ("\n",),
            ("  \ny\n",),
            ("x\0y\ny\n",),
            ("猫" * 86 + "\ny\n",),
            ("q", None),
            ("q", "project:"),
            ("q", "global", "--scope", "global"),
            ("q", "global", "--limit", "21"),
            ("q", "global", "--before-id", "0"),
        ]:
            bad = self.search_cli(*args)
            self.assertNotEqual(bad.returncode, 0)
            self.assertEqual(bad.stdout, "")
        desktop = history_contracts.DesktopPeer(self.path, "search-cli-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        locked = self.search_cli("private-needle\ny\n")
        self.assertNotEqual(locked.returncode, 0)
        self.assertIn("desktop_locked_or_unknown", locked.stderr)
        self.assertNotIn("private-needle", locked.stderr)
        self.assertEqual(locked.stdout, "")
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "declined_or_locked_stdout_empty": True,
                "query_absent_from_stderr": True,
            }
        )

    def test_lock_during_review_withdraws_search_but_preserves_commit_receipt(self):
        host = self.host("cli-receipt")
        context = host.context(project="alpha")
        row = self.put(host, context, "local", "private-fixture")
        entry_id = row["entry"]["id"]
        desktop = history_contracts.DesktopPeer(self.path, "cli-receipt-desktop")
        self.peers.append(desktop)

        def set_lock(locked):
            desktop.lock(locked)
            self.wait_for_lock(host, context, locked)

        def interrupt_review(args, read_only):
            with subprocess.Popen(
                [str(ipc.BINARY), *args, "--scope", "project:alpha"],
                env=self.env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            ) as cli:
                if args[0] == "--memory-search":
                    cli.stdin.write(b"private\n")
                elif not read_only:
                    cli.stdin.write(b"y\n")
                cli.stdin.flush()
                # Wait for the exact interactive prompt, without guessing how
                # long the IPC handshake or the initial scope review took.
                stream = cli.stderr if read_only else cli.stdout
                prompts = 1 if read_only else 2
                seen = b""
                while seen.count(b"[y/N] ") < prompts:
                    self.assertTrue(select.select([stream], [], [], 3)[0])
                    chunk = os.read(stream.fileno(), 4096)
                    self.assertTrue(chunk)
                    seen += chunk
                set_lock(True)
                set_lock(False)
                out, err = cli.communicate(b"y\n", timeout=5)
                return cli.returncode, out, err

        set_lock(False)
        for operation in ["--memory-search", "--memory-stats", "--memory-expiring"]:
            code, out, err = interrupt_review([operation], read_only=True)
            self.assertNotEqual(code, 0)
            self.assertEqual(out, b"")
            self.assertIn(b"desktop_locked_or_unknown", err)
        code, out, err = interrupt_review(
            ["--memory-confidence", str(entry_id), "--value", "771"], read_only=False
        )
        self.assertEqual(code, 0, err)
        self.assertIn(b"memory_confidence_committed", out)
        changed = self.row(host, context, entry_id)
        self.assertEqual(changed["entry"]["revision"], row["entry"]["revision"] + 1)
        self.assertEqual(changed["metadata"]["confidence"]["permille"], 771)

    def test_normal_cli_reviews_changes_cancellation_clear_and_restart(self):
        host = self.host("confidence-cli-observer")
        context = host.context(project="alpha")
        value = "Reviewed text with \u202e terminal direction marker"
        row = self.put(host, context, "cli-memory", value)
        command = [
            str(ipc.BINARY),
            "--memory-confidence",
            str(row["entry"]["id"]),
            "--scope",
            "project:alpha",
            "--socket",
            str(self.path),
            "--value",
        ]
        result = subprocess.run(
            [*command, "750", "--half-life-ms", "86400000"],
            env=self.env,
            input="y\ny\n",
            text=True,
            capture_output=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        self.assertIn("memory_confidence_committed", result.stdout)
        self.assertNotIn("\u202e", result.stdout)
        self.assertIn("\\u202e", result.stdout)
        assessed = self.row(host, context, row["entry"]["id"])
        self.assertEqual(assessed["metadata"]["confidence"]["permille"], 750)
        self.assertEqual(assessed["metadata"]["confidence"]["half_life_ms"], 86400000)
        self.assertEqual(assessed["metadata"]["confidence"]["effective_permille"], 750)
        cancelled = subprocess.run(
            [*command, "250"],
            env=self.env,
            input="y\nn\n",
            text=True,
            capture_output=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(cancelled.returncode, 0, cancelled.stderr)
        self.assertEqual(self.row(host, context, row["entry"]["id"]), assessed)
        self.stop()
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.start()
        host = self.host("confidence-cli-observer")
        context = host.context(project="alpha")
        self.assertEqual(self.row(host, context, row["entry"]["id"]), assessed)
        cleared = subprocess.run(
            [*command, "unknown"],
            env=self.env,
            input="y\ny\n",
            text=True,
            capture_output=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(cleared.returncode, 0, cleared.stderr + cleared.stdout)
        self.assertNotIn(
            "confidence", self.row(host, context, row["entry"]["id"])["metadata"]
        )
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "confidence": 750,
                "cancellation_unchanged": True,
                "restart_retained": True,
                "clear_committed": True,
                "unicode_review_escaped": True,
                "half_life_ms": 86400000,
            }
        )

    def test_decay_policy_is_explicit_and_keeps_retrieval_revocation_and_pause(self):
        self.provider([{"status": 200, "body": envelope(reply())} for _ in range(3)])
        host = self.host("confidence-decay")
        context = host.context(project="alpha")
        row = self.put(host, context, "time-policy", "reviewed time-aware context")
        row = self.assess(host, context, row, 900, 86400000)
        self.assertEqual(row["metadata"]["confidence"]["effective_permille"], 900)
        self.assertEqual(
            self.ask(host, context, "decay-before-consent")["status"], "generated"
        )
        self.assertEqual(self.memories_sent(), [])
        host.send(
            {
                "type": "memory_use",
                "context": context,
                "scopes": [{"kind": "project", "id": "alpha"}],
            }
        )
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(
            self.ask(host, context, "decay-after-consent")["status"], "generated"
        )
        confidence = self.memories_sent()[0]["user_confidence"]
        self.assertEqual(
            (
                confidence["permille"],
                confidence["half_life_ms"],
                confidence["effective_permille"],
            ),
            (900, 86400000, 900),
        )
        host.send({"type": "memory_pause", "paused": True})
        self.assertEqual(host.until("memory_result")["status"], "paused")
        host.send(
            {
                "type": "dialogue_start",
                "turn_id": "decay-paused",
                "context": context,
                "text": "Synthetic question",
                "approved_selection": None,
            }
        )
        self.assertEqual(host.until("dialogue")["status"], "memory_paused")
        self.assertEqual(len(self.requests()), 2)
        host.send({"type": "memory_pause", "paused": False})
        self.assertEqual(host.until("memory_result")["status"], "resumed")
        host.send({"type": "memory_use", "context": context, "scopes": []})
        self.assertEqual(
            host.until("memory_result")["status"], "retrieval_scopes_updated"
        )
        self.assertEqual(
            self.ask(host, context, "decay-after-revoke")["status"], "generated"
        )
        self.assertEqual(self.memories_sent(), [])
        OBSERVATIONS.append(
            {
                "test": self._testMethodName,
                "half_life_ms": 86400000,
                "consent_required": True,
                "pause_no_dispatch": True,
                "revocation_honored": True,
            }
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("use the isolated session " + ipc.SESSION)
    ipc.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(
        Confidence(name) for name in Confidence.__dict__ if name.startswith("test_")
    )
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(
        json.dumps(
            {
                "schema": "eva-memory-confidence/v1",
                "passed": result.wasSuccessful(),
                "tests": result.testsRun,
                "real_provider_calls": 0,
                "binary_sha256": hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
                "observations": OBSERVATIONS,
                "failures": [
                    {"test": str(test), "traceback": trace}
                    for test, trace in result.failures + result.errors
                ],
            },
            indent=2,
        )
        + "\n"
    )
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
