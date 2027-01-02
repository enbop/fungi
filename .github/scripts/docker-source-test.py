"""Release and source run must both stay valid until publication."""
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch

snapshot = runpy.run_path(str(Path(__file__).with_name("docker-source.py")))["snapshot"]
SHA = "a" * 40
RELEASE = dict(id=2, tag_name="nightly", draft=False, prerelease=True, published_at="2026-01-01",
               target_commitish=SHA, body=f"Latest development build from commit {SHA} (Actions run 5, attempt 2)",
               assets=[dict(id=6, name="archive", size=1, state="uploaded", digest="sha256:" + "b" * 64)])
RUN = dict(id=5, run_attempt=2, run_number=3, head_sha=SHA, head_branch="master",
           repository=dict(id=667026379), head_repository=dict(id=667026379),
           event="issue_comment", path=".github/workflows/nightly-comment.yml",
           status="completed", conclusion="success")


def read(release=RELEASE, run=RUN, count=1):
    def public(path):
        if path.startswith("actions/workflows/release-comment.yml/runs?"):
            return dict(total_count=count, workflow_runs=[run])
        tag = release["tag_name"]
        return {f"releases/tags/{tag}": release, "actions/runs/5": run,
                f"git/ref/tags/{tag}": {"object": dict(type="commit", sha=SHA)}}[path]

    with patch.dict(snapshot.__globals__, public=public):
        return snapshot(release["tag_name"])[4]


class NightlySource(unittest.TestCase):
    def test_pending_or_changed_notes(self):
        for body in ("", RELEASE["body"] + "\n\n<!-- fungi-nightly-publication: pending -->"):
            with self.assertRaises(SystemExit):
                read(release=dict(RELEASE, body=body))

    def test_stale_run(self):
        for change in (dict(run_attempt=3), dict(status="queued"), dict(conclusion="failure"),
                       dict(head_sha="c" * 40), dict(head_branch="other"), dict(path="other.yml")):
            with self.assertRaises(SystemExit):
                read(run=dict(RUN, **change))

    def test_replaced_asset(self):
        for change in (dict(id=7), dict(digest="sha256:" + "d" * 64)):
            self.assertNotEqual(read(), read(release=dict(RELEASE, assets=[dict(RELEASE["assets"][0], **change)])))


class StableSource(unittest.TestCase):
    def test_owner_run_and_release(self):
        owner = dict(login="Heap-Hop", id=62206297)
        release = dict(RELEASE, tag_name="v1.0.0", prerelease=False, body="Release notes")
        run = dict(RUN, path=".github/workflows/release-comment.yml", run_attempt=1,
                   actor=owner, triggering_actor=owner)
        self.assertNotEqual(read(release, run), read(dict(release, body="Changed"), run))
        for change in (dict(run_attempt=2), dict(actor=dict(owner, id=1)),
                       dict(triggering_actor=dict(owner, login="other")), dict(conclusion="failure")):
            with self.assertRaises(SystemExit):
                read(release, dict(run, **change))
        for count in (0, 2):
            with self.assertRaises(SystemExit):
                read(release, run, count)
        for change in (dict(target_commitish="master"), dict(prerelease=True), dict(body="")):
            with self.assertRaises(SystemExit):
                read(dict(release, **change), run)


if __name__ == "__main__":
    unittest.main()
