"""Build real stable fixtures offline, then consume their ZIPs like the tag publisher."""

import hashlib
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import test_release
import nightly
import release
from candidate_assets import verified_assets


class AssetTests(unittest.TestCase):
    def prepare(self, owner=False):
        builder = test_release.StableTests()
        self.addCleanup(builder.doCleanups)
        builder.setUp()
        if owner:
            builder.dispatch()
        else:
            builder.proposal()
        origin, self.items = builder.artifacts()
        builder.stage()
        self.blobs = {}
        for item in self.items:
            files = (Path("downloads") / item["name"]).iterdir()
            self.store(item, {p.name: p.read_bytes() for p in files})
        with patch.dict(os.environ, STAGE_IDS="1,2,3,4,5,6"):
            release.main("verify")
        report = Path("candidate.json").read_bytes()
        self.approval = dict(pr=8, sha=release.SHA, tag=release.TAG, run_id=release.RUN,
                             notes_digest=hashlib.sha256(b"Notes\n").hexdigest(), comment=None if owner else 9)
        self.proof = dict(id=7, name="stable-evidence", workflow_run=origin, expired=False)
        self.items.append(self.proof)
        self.store(self.proof, {"candidate.json": report})
        return builder

    def store(self, item, entries):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
            for filename, data in entries.items():
                z.writestr(filename, data)
        blob = self.blobs[item["id"]] = buf.getvalue()
        item.update(size_in_bytes=len(blob), digest="sha256:" + hashlib.sha256(blob).hexdigest())
        if item["name"] == "stable-evidence":
            self.approval.update(evidence_id=item["id"], evidence_digest=item["digest"])

    def verify(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        with patch.object(nightly, "TEMP", root):
            return verified_assets(self.approval, self.items, self.blobs.__getitem__)

    def test_prepared_bytes(self):
        self.prepare()
        assets = self.verify()
        self.assertEqual(len(assets), 12)
        for name, (path, _, _) in assets.items():
            self.assertEqual(Path(path).read_bytes(), (Path("downloads") / Path(path).parent.name / name).read_bytes())

    def test_owner_dispatch(self):
        self.prepare(owner=True)
        self.assertEqual(len(self.verify()), 12)

    def test_origin_and_selection(self):
        self.prepare()
        for obj, fields in ((self.approval, dict(evidence_id=99)), (self.approval, dict(evidence_digest="other")),
                            (self.approval, dict(pr=9)), (self.approval, dict(comment=None)),
                            (self.approval, dict(notes_digest="0" * 64)), (self.items[0], dict(id=2)),
                            (self.items[0], dict(expired=True)), (self.items[0], dict(size_in_bytes=250_000_001)),
                            (self.proof["workflow_run"], dict(head_repository_id=1))):
            with self.subTest(fields=fields), patch.dict(obj, fields), self.assertRaises(SystemExit):
                self.verify()
        with patch.dict(self.proof["workflow_run"], id=222), patch.dict(self.approval, run_id=222):
            with self.assertRaisesRegex(SystemExit, "Manifest mismatch"):
                self.verify()
        for key, data in self.blobs.copy().items():
            with patch.dict(self.blobs, {key: data[:-1] + b"!"}), self.assertRaisesRegex(SystemExit, "digest"):
                self.verify()

    def test_consistent_archive_wrong_evidence(self):
        self.prepare()
        doc = json.loads(Path("candidate.json").read_bytes())
        stage = doc["stages"]["stable-linux-x86_64"]
        asset = doc["assets"]["fungi-linux-x86_64.tar.gz"]
        for obj, fields in ((doc, dict(attempt=True)), (stage, dict(id=99)), (stage, dict(digest="other")),
                            (stage, dict(manifest_sha256="other")), (asset, dict(size=1)), (asset, dict(digest="other"))):
            with self.subTest(fields=fields), patch.dict(obj, fields), self.assertRaisesRegex(SystemExit, "evidence"):
                self.store(self.proof, {"candidate.json": json.dumps(doc, sort_keys=True, separators=(",", ":")).encode()})
                self.verify()

    def test_unexpected_members(self):
        self.prepare()
        link = zipfile.ZipInfo("candidate.json")
        link.external_attr = 0o120777 << 16
        for entries in ({"../candidate.json": b"x"}, {"candidate.json": b"x", "extra": b"x"},
                        {"candidate.json": bytes(65_537)}, {link: b"x"}):
            with self.subTest(names=list(entries)), self.assertRaisesRegex(SystemExit, "files|member"):
                self.store(self.proof, entries)
                self.verify()

    def test_altered_stage_bytes(self):
        self.prepare()
        item = self.items[0]
        files = {p.name: p.read_bytes() for p in (Path("downloads") / item["name"]).iterdir()}
        for name in files.keys() - {"manifest.json"}:
            self.store(item, {**files, name: b"x" + files[name]})
            with self.subTest(name=name), self.assertRaisesRegex(SystemExit, "Manifest mismatch|ZIP member"):
                self.verify()

    def test_ambiguous_manifest(self):
        self.prepare()
        item = self.items[0]
        files = {p.name: p.read_bytes() for p in (Path("downloads") / item["name"]).iterdir()}
        original = files["manifest.json"]
        for ambiguous in (b'{"attempt":1,' + original[1:], original.replace(b'"attempt": 1', b'"attempt": true')):
            self.store(item, {**files, "manifest.json": ambiguous})
            with self.assertRaisesRegex(SystemExit, "manifest values"):
                self.verify()
