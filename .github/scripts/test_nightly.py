"""Offline tests for nightly retries and the mutable release boundary."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

with patch.dict(os.environ, GITHUB_SHA="a" * 40, GITHUB_RUN_ID="101",
                GITHUB_RUN_ATTEMPT="1", RUNNER_TEMP="."):
    import nightly


def history():
    jobs = {
        "authorize": dict(conclusion="success"),
        "publish": dict(status="completed", conclusion="skipped", runner_id=None,
                        runner_name=None, steps=[]),
    }
    for platform in nightly.PLATFORMS:
        jobs["stage-" + platform] = dict(status="completed", conclusion="success",
                                         runner_id=1, started_at="start", completed_at="end",
                                         steps=[dict(name="Store nightly", conclusion="success")])
    return jobs


class StageTests(unittest.TestCase):
    def setUp(self):
        self.attempts = {1: history(), 2: history()}
        self.enterContext(patch.object(nightly, "jobs", side_effect=self.attempts.__getitem__))

    def test_first_attempt_and_arm_retry_with_copied_successes(self):
        expected = dict.fromkeys(nightly.PLATFORMS, 1)
        self.assertEqual(nightly.select_attempts(), expected)
        self.attempts[1]["stage-macos-aarch64"]["conclusion"] = "cancelled"
        self.attempts[2]["stage-macos-aarch64"]["runner_id"] = 2
        with patch.object(nightly, "ATTEMPT", 2):
            expected["macos-aarch64"] = 2
            self.assertEqual(nightly.select_attempts(), expected)
            self.attempts[2]["stage-linux-x86_64"]["conclusion"] = "failure"
            with self.assertRaisesRegex(SystemExit, "Incomplete latest"):
                nightly.select_attempts()

    def test_allocated_publisher_or_run_marker_blocks_retry(self):
        self.attempts[1]["publish"].update(conclusion="cancelled", runner_id=1)
        with patch.object(nightly, "ATTEMPT", 2), self.assertRaisesRegex(SystemExit, "already started"):
            nightly.select_attempts()
        with patch.object(nightly, "items", return_value=[dict(name="publish-started")]):
            with self.assertRaisesRegex(SystemExit, "already attempted"):
                nightly.select()

    @unittest.skipUnless(shutil.which("rustc"), "requires rustc")
    def test_optimized_build_info_emits_marker(self):
        source = ('#[path = "crates/config/src/build_info.rs"] mod info; '
                  'fn main() { println!("{}", info::build_commit()); }')
        env = dict(os.environ, CARGO_PKG_VERSION=nightly.VERSION, FUNGI_DIST_CHANNEL="nightly",
                   FUNGI_BUILD_COMMIT=nightly.SHA[:12])
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "probe"
            subprocess.run(["rustc", "--edition=2024", "-O", "-Clto", "-Cstrip=symbols",
                            "-Adead_code", "-", "-o", binary], input=source, text=True, env=env, check=True)
            nightly.check_build_marker(binary.read_bytes())

    def test_build_marker_is_independent_of_cli_literal_layout(self):
        sha = nightly.SHA[:12]
        version = nightly.VERSION
        split = f"{sha}2025-01-01T00:00:00Znightly".encode()
        marker = f"\0fungi-build-v1:{version}:nightly:{sha}\0".encode()
        nightly.check_build_marker(split + marker)
        legacy = f"version: {version}\n{sha}nightly".encode()
        for invalid in (b"", marker.replace(b"nightly", b"stable"),
                        marker.replace(sha.encode(), b"b" * 12),
                        marker.replace(version.encode(), b"0.0.0"), marker[:-1]):
            with self.subTest(marker=invalid), self.assertRaisesRegex(SystemExit, "build marker"):
                nightly.check_build_marker(split + legacy + invalid)

    def test_binary_headers(self):
        elf = b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + bytes.fromhex("0300b700") + bytes(44)
        mach = bytes.fromhex("cffaedfe070000010300000002000000") + bytes(16)
        pe = b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0\x64\x86" + bytes(18) + b"\x0b\x02"
        nightly.check_executable("android-aarch64", elf)
        nightly.check_executable("macos-x86_64", mach)
        nightly.check_executable("windows-x86_64", pe)
        text = f"version: {nightly.VERSION}\n{nightly.SHA[:12]}nightly".encode()
        for target, binary in [("linux-x86_64", elf), ("macos-aarch64", mach),
                               ("windows-x86_64", pe.replace(b"\x64\x86", b"\x64\xaa")),
                               ("android-aarch64", text)]:
            with self.subTest(target=target), self.assertRaisesRegex(SystemExit, "architecture"):
                nightly.check_executable(target, binary)


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.release = dict(id=1, tag_name="nightly", draft=False, prerelease=True,
                            immutable=False, body="Previous notes", assets=[])
        self.writes = []
        self.fault = None
        assets = {"example": ("file", 1, "sha256:" + "b" * 64)}
        self.plan = Path(self.enterContext(tempfile.TemporaryDirectory())) / "plan.json"
        self.plan.write_text(json.dumps(dict(release_id=1, assets=assets)))
        self.enterContext(patch.object(nightly, "verify", return_value=assets))
        self.enterContext(patch.object(nightly, "api", side_effect=self.api))
        self.enterContext(patch.object(nightly.subprocess, "run", side_effect=self.upload))

    def api(self, path, *args):
        if path == "releases/tags/nightly":
            return self.release.copy()
        self.assertEqual(path, "releases/1")
        self.assertEqual(args[:3], ("--method", "PATCH", "-f"))
        body = args[3].removeprefix("body=")
        self.writes.append(body)
        if self.fault == "notes" and "upload" in self.writes:
            raise OSError("notes failed")
        self.release["body"] = body
        if self.fault == "response":
            raise OSError("lost response")
        if self.fault == "readback":
            self.release["body"] += "changed"
        return self.release.copy()

    def upload(self, args, check):
        self.assertTrue(check)
        self.assertEqual(args[1:4], ["release", "upload", "nightly"])
        self.assertIn(nightly.PENDING, self.release["body"])
        self.writes.append("upload")
        self.release["assets"] = [dict(name="example", state="uploaded", size=1,
                                       digest="sha256:" + "b" * 64)]
        if self.fault == "partial":
            raise OSError("interrupted")
        if self.fault == "tamper":
            self.release["assets"][0]["digest"] = "bad"

    def test_queued_run_refuses_partial_release_until_manual_reconciliation(self):
        self.fault = "partial"
        with self.assertRaises(OSError):
            nightly.publish(self.plan)
        self.assertTrue(self.release["body"].startswith("Previous notes\n\n<!-- "))
        self.assertIn("pending run=101 ", self.release["body"])
        self.fault = None
        with patch.object(nightly, "RUN", 102), self.assertRaisesRegex(SystemExit, "pending"):
            nightly.publish(self.plan)
        self.assertEqual(len(self.writes), 2)
        self.release["body"] = "Manually reconciled"
        with patch.object(nightly, "RUN", 103):
            nightly.publish(self.plan)
        self.assertIn("run 103,", self.release["body"])
        self.assertNotIn(nightly.PENDING, self.release["body"])

    def test_failed_writes_leave_guard(self):
        for fault in ("response", "readback", "tamper", "notes"):
            self.fault = fault
            self.release["body"] = "Previous notes"
            self.writes.clear()
            with self.subTest(fault=fault):
                with self.assertRaises((SystemExit, OSError)):
                    nightly.publish(self.plan)
                self.assertIn(nightly.PENDING, self.release["body"])
                self.assertEqual("upload" in self.writes, fault in ("tamper", "notes"))

    def test_malformed_guard_blocks_all_writes(self):
        self.release["body"] = "<!-- fungi-nightly-publication:"
        with self.assertRaisesRegex(SystemExit, "pending"):
            nightly.publish(self.plan)
        self.assertEqual(self.writes, [])

    def test_verified_notes_then_separate_clear_allows_next_run(self):
        nightly.publish(self.plan)
        guarded, upload, marked_notes, notes = self.writes
        self.assertEqual(upload, "upload")
        self.assertIn(nightly.PENDING, guarded)
        self.assertTrue(marked_notes.startswith(notes + "\n\n<!-- "))
        self.assertIn(nightly.PENDING, marked_notes)
        self.assertNotIn(nightly.PENDING, notes)
        self.assertEqual(self.release["body"], notes)
        with patch.object(nightly, "RUN", 103):
            nightly.publish(self.plan)
        self.assertIn("run 103,", self.release["body"])
