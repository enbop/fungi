"""Exercise the stable release entry point without contacting GitHub."""

import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

with patch.dict(os.environ, GITHUB_SHA="a" * 40, GITHUB_RUN_ID="101",
                GITHUB_RUN_ATTEMPT="1", RUNNER_TEMP="."):
    import nightly
    import release


def executable(target):
    if target.startswith("windows"):
        return b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0\x64\x86" + bytes(18) + b"\x0b\x02"
    arm = target.endswith("aarch64")
    if target.startswith("macos"):
        cpu = 0x0100000C if arm else 0x01000007
        return b"\xcf\xfa\xed\xfe" + cpu.to_bytes(4, "little") + bytes(4) + b"\x02" + bytes(19)
    return b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + bytes([3, 0, 183 if arm else 62]) + bytes(45)


class StableTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(nightly, "TEMP", root))
        self.enterContext(patch.object(nightly, "PROTO", nightly.PROTO.resolve()))
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(root)
        owner = dict(login="Heap-Hop", id=62206297)
        repo = dict(full_name="enbop/fungi", id=667026379, default_branch="master")
        self.comment = dict(id=9, node_id="C", body="/release", user=owner, created_at="2", updated_at="2",
                            issue_url="https://api.github.com/repos/enbop/fungi/issues/8")
        self.event = dict(action="created", repository=repo, sender=owner, comment=self.comment,
                          issue=dict(number=8, state="closed", pull_request={"url": "pr"}))
        self.enterContext(patch.dict(os.environ, GITHUB_EVENT_NAME="issue_comment", GITHUB_RUN_ATTEMPT="1",
                                      GITHUB_ACTOR="Heap-Hop", GITHUB_TRIGGERING_ACTOR="Heap-Hop",
                                      GITHUB_ACTOR_ID="62206297", GITHUB_REF="refs/heads/master",
                                      GITHUB_REPOSITORY="enbop/fungi", GITHUB_EVENT_PATH="event.json",
                                      GITHUB_OUTPUT="output", FUNGI_DIST_CHANNEL="stable"))
        Path("event.json").write_text(json.dumps(self.event))
        Path("CHANGELOG.md").write_text(f"## [{release.VERSION}]\n\nNotes\n")
        self.run_info = dict(id=release.RUN, head_sha=release.SHA, head_branch="master", repository=repo,
                             head_repository=repo, actor=owner, triggering_actor=owner, run_attempt=1,
                             event="issue_comment", path=".github/workflows/release-comment.yml")
        self.pr = dict(merged=True, merged_at="1", merge_commit_sha=release.SHA, base=dict(repo=repo, ref="master"))
        self.branch = dict(name="master", commit=dict(sha=release.SHA), protected=True)
        self.refs, self.rows, self.writes = [], [], []
        self.responses = {f"actions/runs/{release.RUN}": self.run_info, "issues/comments/9": self.comment,
                          "pulls/8": self.pr, "branches/master": self.branch,
                          "git/matching-refs/tags/v": self.refs, "releases?per_page=100&page=1": self.rows}
        self.tests = {}
        for workflow in ("tests.yml", "android-tests.yml"):
            test = dict(self.run_info, path=".github/workflows/" + workflow, event="push",
                        status="completed", conclusion="success")
            self.tests[workflow] = test
            key = f"actions/workflows/{workflow}/runs?branch=master&event=push&head_sha={release.SHA}&per_page=1"
            self.responses[key] = {"workflow_runs": [test]}
        self.enterContext(patch.object(release, "api", side_effect=self.responses.__getitem__))
        self.enterContext(patch.object(release.subprocess, "check_output", return_value=release.SHA))
        self.unedited = self.enterContext(patch.object(release, "unedited", return_value=True))
        self.enterContext(patch.object(release, "write", side_effect=self.write))
        self.fault = None

    def test_owner_and_run(self):
        release.main("check")
        for env in (dict(GITHUB_ACTOR_ID="274148099"), dict(GITHUB_TRIGGERING_ACTOR="enbop-dev"),
                    dict(GITHUB_RUN_ATTEMPT="2"), dict(GITHUB_REF="refs/heads/other")):
            with patch.dict(os.environ, env), self.assertRaises(SystemExit):
                release.main("check")
        for obj, change in ((self.run_info, dict(run_attempt=2)), (self.run_info, dict(path="other")),
                            (self.run_info, dict(triggering_actor=dict(login="Heap-Hop", id=1))),
                            (self.branch, dict(protected=False)), (self.branch, dict(commit=dict(sha="b" * 40))),
                            (self.pr, dict(merge_commit_sha="b" * 40)), (self.pr, dict(merged_at="3")),
                            (self.comment, dict(body="/Release")), (self.comment, dict(updated_at="3")),
                            (self.tests["tests.yml"], dict(status="in_progress")),
                            (self.tests["android-tests.yml"], dict(event="pull_request"))):
            with patch.dict(obj, change), self.assertRaises(SystemExit):
                release.main("check")
        self.unedited.return_value = False
        with self.assertRaisesRegex(SystemExit, "Comment changed"):
            release.main("check")
        self.assertFalse(self.writes)

    def test_release_notes(self):
        for invalid in ("", "## [1.2.3]\n", "## [1.2.3]\nA\n## [1.2.3]\nB"):
            Path("CHANGELOG.md").write_text(invalid)
            with self.assertRaises(SystemExit):
                release.stable_notes("1.2.3")
        Path("CHANGELOG.md").write_text("## [1.2.3] - 2026-01-01\n~~~\n## example\n~~~\n## [1.2.2]\nold")
        self.assertEqual(release.stable_notes("1.2.3"), "~~~\n## example\n~~~\n")

    def test_existing_or_newer_versions(self):
        for tag in (release.TAG, "v999.0.0"):
            self.rows[:] = [dict(tag_name=tag, draft=True)]
            with self.assertRaises(SystemExit):
                release.main("check")
            self.rows.clear()
            self.refs[:] = [dict(ref="refs/tags/" + tag)]
            with self.assertRaises(SystemExit):
                release.main("check")
            self.refs.clear()

    def test_select_only_this_run(self):
        run = dict(id=release.RUN, head_sha=release.SHA, head_branch="master",
                   repository_id=release.REPO_ID, head_repository_id=release.REPO_ID)
        items = [dict(name=name, id=i, workflow_run=run, expired=False, size_in_bytes=10,
                      digest="sha256:" + "0" * 64) for i, name in enumerate(release.STAGES, 1)]
        self.responses[f"actions/runs/{release.RUN}/artifacts?per_page=100"] = dict(total_count=6, artifacts=items)
        release.main("select")
        self.assertEqual(Path("output").read_text().strip(), "ids=1,2,3,4,5,6")
        for obj, change in ((run, dict(id=0)), (run, dict(head_sha="b" * 40)), (items[0], dict(id=2)),
                            (items[0], dict(expired=True)), (items[0], dict(name="other"))):
            with patch.dict(obj, change), self.assertRaises(SystemExit):
                release.main("select")

    def stage(self, marker=None):
        Path("downloads").mkdir()
        for name, (target, _) in release.STAGES.items():
            binary = Path("target", target, "release", "fungi.exe" if target.startswith("windows") else "fungi")
            binary.parent.mkdir(parents=True)
            record = f"\0fungi-build-v1:{release.VERSION}:stable:{release.SHA[:12]}\0".encode()
            binary.write_bytes(executable(target) + (marker if marker is not None else record))
            with patch.dict(os.environ, PLATFORM=target, TARGET=target):
                release.main("package")
            Path("package").rename(Path("downloads", name))

    def test_invalid_markers_with_valid_archive_hashes(self):
        marker = f"\0fungi-build-v1:{release.VERSION}:stable:{release.SHA[:12]}\0".encode()
        for i, bad in enumerate((b"", marker + marker, marker.replace(b"stable", b"nightly"),
                                 marker.replace(release.SHA[:12].encode(), b"b" * 12),
                                 marker.replace(release.VERSION.encode(), b"invalid"), marker[:-1])):
            with self.subTest(case=i):
                current = Path.cwd()
                folder = current / str(i)
                folder.mkdir()
                for name in ("event.json", "CHANGELOG.md"):
                    (folder / name).write_bytes(Path(name).read_bytes())
                os.chdir(folder)
                with patch.object(nightly, "TEMP", folder):
                    self.stage(bad)
                    with self.assertRaisesRegex(SystemExit, "build marker"):
                        release.main("publish")
                os.chdir(current)
        self.assertFalse(self.writes)

    def test_manifest_binds_full_sha_and_request(self):
        self.stage()
        record = Path("downloads/stable-android-aarch64/manifest.json")
        manifest = json.loads(record.read_text())
        for key in ("sha", "attempt", "comment", "channel", "run_id", "version", "target", "notes_digest"):
            changed = release.SHA[:12] + "b" * 28 if key == "sha" else "other"
            record.write_text(json.dumps(dict(manifest, **{key: changed})))
            with self.assertRaisesRegex(SystemExit, "Manifest mismatch"):
                release.main("publish")
        self.assertFalse(self.writes)

    def write(self, path, body, method="POST"):
        self.writes.append((method, path))
        if path == "git/refs":
            self.assertEqual(body, dict(ref="refs/tags/" + release.TAG, sha=release.SHA))
            ref = dict(ref=body["ref"], object=dict(type="commit", sha=release.SHA))
            self.refs.append(ref)
            self.responses["git/ref/tags/" + release.TAG] = ref
        elif path == "releases":
            self.assertEqual(body["body"], "Notes\n")
            self.assertTrue(body["draft"])
            self.draft = dict(body, id=5, prerelease=False, assets=[])
            self.rows.append(self.draft)
            self.responses["releases/5"] = self.draft
            return self.draft.copy()
        elif path.startswith("releases/5/assets?name="):
            if self.fault == "interruption":
                raise OSError("lost response")
            assets = self.draft["assets"]
            assets.append(dict(name=path.split("=")[1], id=len(assets) + 1, size=len(body), state="uploaded",
                               digest="sha256:" + hashlib.sha256(body).hexdigest()))
            if self.fault == "digest":
                assets[0]["digest"] = "bad"
            if self.fault == "master":
                self.branch["protected"] = False
            if self.fault == "tag":
                self.refs[0]["object"]["sha"] = "b" * 40
        else:
            self.assertEqual((method, path), ("PATCH", "releases/5"))
            self.assertEqual(len(self.draft["assets"]), 12)
            self.assertEqual(body, dict(draft=False, prerelease=False, make_latest="true"))
            self.draft.update(body)
            self.responses["releases/latest"] = dict(self.draft, id=7) if self.fault == "latest" else self.draft
            return self.draft

    def test_complete_publication_and_replay(self):
        self.stage()
        release.main("publish")
        self.assertEqual(len(self.writes), 15)
        with self.assertRaises(SystemExit):
            release.main("publish")
        self.assertEqual(len(self.writes), 15)

    def test_interrupted_upload_leaves_reservation(self):
        self.stage()
        self.fault = "interruption"
        with self.assertRaises(OSError):
            release.main("publish")
        with self.assertRaises(SystemExit):
            release.main("publish")
        self.assertEqual(len(self.writes), 3)
        self.assertTrue(self.draft["draft"])

    def test_recheck_before_publish(self):
        self.stage()
        for fault in ("digest", "master", "tag"):
            self.fault = fault
            self.refs.clear()
            self.rows.clear()
            self.branch["protected"] = True
            with self.subTest(fault=fault), self.assertRaises(SystemExit):
                release.main("publish")
            self.assertTrue(self.draft["draft"])
        self.assertNotIn(("PATCH", "releases/5"), self.writes)

    def test_wrong_latest_blocks_tap(self):
        self.stage()
        self.fault = "latest"
        with self.assertRaisesRegex(SystemExit, "Stable release changed"):
            release.main("publish")
        self.assertFalse(self.draft["draft"])
