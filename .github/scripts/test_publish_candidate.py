"""Exercise both publisher commands offline, using local one-use signing keys and fake GitHub APIs."""

import json
import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

import test_candidate_assets
import nightly
import publish_candidate as pub
import release


class PolicyTests(unittest.TestCase):
    def test_pinned_preparation_workflow(self):
        blob = subprocess.check_output(["git", "hash-object", release.WORKFLOW],
                                       cwd=Path(__file__).resolve().parents[2], text=True)
        self.assertEqual(blob.strip(), pub.PREPARE_BLOB)


class PublisherTests(unittest.TestCase):
    def setUp(self):
        source = test_candidate_assets.AssetTests()
        self.addCleanup(source.doCleanups)
        self.builder = source.prepare()
        self.items = source.items
        self.data = source.approval
        self.enterContext(patch.object(pub, "download", side_effect=source.blobs.__getitem__))
        self.enterContext(patch.object(pub, "RUN", 202))
        self.enterContext(patch.object(pub.time, "time", return_value=1800000000))
        self.enterContext(patch.object(nightly, "TEMP", Path("transfer")))
        nightly.TEMP.mkdir()
        self.responses = self.builder.responses
        for obj in (pub, nightly):
            self.enterContext(patch.object(obj, "api", side_effect=self.responses.__getitem__))
        subprocess.check_output.return_value = pub.SHA + "\n" + pub.PREPARE_BLOB
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", "private"], check=True)
        key = subprocess.run(["openssl", "pkey", "-in", "private", "-pubout", "-outform", "DER"],
                             capture_output=True, check=True).stdout[-32:]
        sender = dict(login="controller[bot]", type="Bot", id=123)
        self.event = dict(repository=self.builder.event["repository"], inputs={}, sender=sender)
        os.environ["GITHUB_WORKFLOW_REF"] = f"{pub.REPO}/{pub.WORKFLOW}@refs/heads/master"
        os.environ.update(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_ACTOR=sender["login"],
                          GITHUB_ACTOR_ID="123", GITHUB_TRIGGERING_ACTOR=sender["login"], GITHUB_WORKFLOW_SHA=pub.SHA,
                          CONTROLLER_ID="123", CONTROLLER_ED25519=key.hex(), STABLE_MODE="dispatch")
        self.run = self.builder.run_info
        self.run.update(workflow_id=pub.PREPARE_ID, created_at="2027-01-15T07:00:00Z",
                        updated_at="2027-01-15T07:50:00Z", status="completed", conclusion="success")
        self.publisher = dict(self.run, id=pub.RUN, event="workflow_dispatch", path=pub.WORKFLOW,
                              actor=sender, triggering_actor=sender)
        self.responses[f"actions/runs/{pub.RUN}"] = self.publisher
        self.history = dict(workflow_runs=[self.publisher], total_count=1)
        self.responses[f"actions/workflows/publish-tag.yml/runs?event=workflow_dispatch&head_sha={pub.SHA}&per_page=100"] = self.history
        names = ["publish", "authorize", "verify-candidate"] + ["stage-" + p for p in nightly.PLATFORMS]
        self.jobs = []
        for i, name in enumerate(names):
            steps = (["Build stable CLI", "Store stable"] if name.startswith("stage-") else
                     ["Store candidate evidence"] if name == "verify-candidate" else [])
            self.jobs.append(dict(id=i+1, name=name, run_id=release.RUN, run_attempt=1, head_sha=pub.SHA,
                                  status="completed", conclusion="skipped" if name == "publish" else "success",
                                  steps=[dict(name=s, conclusion="success") for s in steps]))
        self.responses[f"actions/runs/{release.RUN}/attempts/1/jobs?per_page=100&page=1"] = dict(
            total_count=len(self.jobs), jobs=self.jobs)
        for item in self.items:
            item["expires_at"] = "2027-01-20T00:00:00Z"
        self.responses[f"actions/runs/{release.RUN}/artifacts?per_page=100&page=1"] = dict(
            total_count=len(self.items), artifacts=self.items)
        assets = json.loads(Path("candidate.json").read_bytes())["assets"]
        self.data.update(kind=pub.EVENT, repo_id=pub.REPO_ID, owner_id=pub.OWNER[1], workflow_blob=pub.PREPARE_BLOB,
                         request_digest="sha256:" + "c" * 64, assets_digest="sha256:" + pub.sha256(pub.canonical(assets)),
                         issued_at=1799999999, expires_at=1800001200)
        self.sign()

    def sign(self):
        Path("message").write_bytes(pub.canonical(self.data))
        signature = subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "private", "-in", "message"],
                                   capture_output=True, check=True).stdout.hex()
        self.event["inputs"]["receipt"] = pub.canonical(dict(approval=self.data, signature=signature)).decode()
        Path("event.json").write_text(json.dumps(self.event))

    def transfer(self):
        pub.main("verify")
        self.assertFalse(self.builder.writes)
        os.environ["SNAPSHOT"] = Path("output").read_text().strip().removeprefix("snapshot=")

    def test_publish_without_rebuild_reserves_one_tag(self):
        self.transfer()
        with patch.object(nightly, "verify_packages", side_effect=AssertionError("archive parsed in writer")):
            pub.main("publish")
        self.assertEqual(len(self.builder.writes), 15)
        self.assertEqual(self.builder.writes[:2], [("POST", "git/refs"), ("POST", "releases")])
        self.assertEqual(self.builder.writes[-1], ("PATCH", "releases/5"))
        self.assertEqual(len(self.builder.refs), 1)
        with self.assertRaises(SystemExit):
            pub.main("publish")
        self.assertEqual(len(self.builder.writes), 15)

    def test_dispatch_and_replay(self):
        for key, value in (("STABLE_MODE", "comment"), ("GITHUB_RUN_ATTEMPT", "2"), ("GITHUB_ACTOR_ID", "5"),
                           ("GITHUB_EVENT_NAME", "repository_dispatch"), ("GITHUB_REF", "refs/tags/" + pub.TAG),
                           ("GITHUB_WORKFLOW_SHA", "b" * 40), ("GITHUB_WORKFLOW_REF", "other@refs/heads/master")):
            with self.subTest(key=key), patch.dict(os.environ, {key:value}), self.assertRaises(SystemExit):
                pub.main("verify")
        self.history.update(total_count=2)
        self.history["workflow_runs"].append(dict(self.publisher, id=100, run_number=1))
        with self.assertRaisesRegex(SystemExit, "Repeated dispatch"):
            pub.main("verify")
        self.assertFalse(self.builder.writes)

    def test_dispatch_does_not_accept_extra_instructions(self):
        for obj, change in ((self.event["inputs"], dict(ref="other")), (self.event["sender"], dict(type="User"))):
            with patch.dict(obj, change), self.assertRaisesRegex(SystemExit, "Untrusted dispatch"):
                Path("event.json").write_text(json.dumps(self.event))
                pub.main("verify")
        self.assertFalse(self.builder.writes)

    def test_signed_target_and_expiry(self):
        for fields in (dict(owner_id=1), dict(repo_id=123), dict(sha="b"*40), dict(tag=pub.TAG + "1"),
                       dict(workflow_blob="e"*40), dict(notes_digest="0"*64), dict(run_id=True),
                       dict(extra=True), dict(expires_at=1800000000), dict(issued_at=1800000001)):
            with self.subTest(fields=fields), patch.dict(self.data, fields), self.assertRaises(SystemExit):
                self.sign()
                pub.main("verify")
        self.sign()
        Path("event.json").write_text(json.dumps(self.event).replace("c"*64, "d"*64))
        with self.assertRaises(subprocess.CalledProcessError):
            pub.main("verify")
        self.assertFalse(self.builder.writes)

    def test_reject_stale_or_wrong_origin(self):
        for obj, fields in ((self.publisher, dict(event="repository_dispatch")), (self.publisher, dict(path="other")),
                            (self.publisher, dict(head_branch="other")), (self.builder.branch, dict(protected=False)),
                            (self.run, dict(workflow_id=1)), (self.run, dict(run_attempt=2)),
                            (self.run, dict(created_at="2027-01-01T00:00:00Z")), (self.run, dict(head_sha="b"*40)),
                            (self.jobs[0], dict(conclusion="success")), (self.jobs[2], dict(steps=[])),
                            (self.jobs[3], dict(conclusion="skipped")), (self.jobs[4], dict(name=self.jobs[5]["name"])),
                            (self.jobs[5]["steps"][0], dict(conclusion="skipped")),
                            (self.items[0], dict(expires_at="2027-01-15T08:01:00Z"))):
            with self.subTest(fields=fields), patch.dict(obj, fields), self.assertRaises(SystemExit):
                pub.main("verify")
        self.assertFalse(self.builder.writes)

    def test_writer_rechecks_before_first_write(self):
        self.transfer()
        self.builder.refs.append(dict(ref="refs/tags/" + pub.TAG))
        with self.assertRaisesRegex(SystemExit, "newer"):
            pub.main("publish")
        self.builder.refs.clear()
        self.builder.rows.append(dict(id=9, tag_name=pub.TAG, draft=True))
        with self.assertRaisesRegex(SystemExit, "newer"):
            pub.main("publish")
        self.builder.rows.clear()
        with patch.dict(self.items[0], id=99), self.assertRaisesRegex(SystemExit, "artifacts changed"):
            pub.main("publish")
        (nightly.TEMP / "verified" / nightly.PROTO.name).write_bytes(b"other")
        with self.assertRaisesRegex(SystemExit, "Asset set"):
            pub.main("publish")
        self.assertFalse(self.builder.writes)

    def test_version_taken_during_reauthorization(self):
        for rows, collision in ((self.builder.refs, dict(ref="refs/tags/" + pub.TAG)),
                                (self.builder.rows, dict(id=9, tag_name=pub.TAG, draft=True))):
            with self.subTest(collision=collision), patch.object(release, "write", side_effect=AssertionError):
                with self.assertRaisesRegex(SystemExit, "newer"):
                    release.publish({}, "Notes", reauthorize=lambda: rows.append(collision))
            rows.clear()

    def test_expiry_while_rechecking_github(self):
        self.transfer()
        expiry = self.data["expires_at"]
        # Preflight succeeds, but approval expires before the first write.
        with patch.object(pub.time, "time", side_effect=[expiry-1] * 2 + [expiry]):
            with self.assertRaisesRegex(SystemExit, "expired before write"):
                pub.main("publish")
        self.assertFalse(self.builder.writes)
        # If the final draft check crosses the deadline, never make it public.
        with patch.object(pub.time, "time", side_effect=[expiry-1] * 5 + [expiry]):
            with self.assertRaisesRegex(SystemExit, "expired before write"):
                pub.main("publish")
        self.assertTrue(self.builder.draft["draft"])
        self.assertNotIn(("PATCH", "releases/5"), self.builder.writes)

    def test_expiry_after_reservation_leaves_only_tag(self):
        self.transfer()
        expiry = self.data["expires_at"]
        with patch.object(pub.time, "time", side_effect=[expiry-1] * 3 + [expiry]):
            with self.assertRaisesRegex(SystemExit, "expired before write"):
                pub.main("publish")
        self.assertEqual(self.builder.writes, [("POST", "git/refs")])
        with self.assertRaisesRegex(SystemExit, "newer"):
            pub.main("publish")
        self.assertEqual(len(self.builder.writes), 1)

    def test_master_changes_during_upload(self):
        self.transfer()
        self.builder.fault = "master"
        with self.assertRaisesRegex(SystemExit, "branch protection"):
            pub.main("publish")
        self.assertTrue(self.builder.draft["draft"])
        self.assertNotIn(("PATCH", "releases/5"), self.builder.writes)
