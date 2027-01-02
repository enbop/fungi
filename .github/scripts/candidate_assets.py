"""Reconstruct stable candidate evidence from approved, immutable artifact IDs."""

import hashlib
import io
import json
import stat
import zipfile

import nightly
from nightly import REPO_ID, SHA, require
from release import STAGES, TAG, candidate_report


def manifest_object(pairs):
    # Python's equality treats true and 1.0 as 1. The producer only uses strings,
    # integers and nested objects. Reject ambiguous input before verify_packages.
    require(len(dict(pairs)) == len(pairs) and all(type(v) in (str, int, dict) for _, v in pairs),
            "Invalid manifest values")
    return dict(pairs)


def members(artifact, names, download):
    data = download(artifact["id"])
    require(len(data) == artifact["size_in_bytes"]
            and "sha256:" + hashlib.sha256(data).hexdigest() == artifact["digest"], "Artifact digest mismatch")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        require(len(archive.infolist()) == len(names) and set(archive.namelist()) == names,
                "Unexpected artifact files")
        for name in names:
            entry = archive.getinfo(name)
            limit = 200_000_000 if name.endswith(".tar.gz") else 65_536
            if name == nightly.PROTO.name:
                limit = nightly.PROTO.stat().st_size
            require(entry.orig_filename == name and 0 < entry.file_size <= limit
                    and stat.S_IFMT(entry.external_attr >> 16) in (0, stat.S_IFREG)
                    and not entry.external_attr & 0x10 and not entry.flag_bits & 1
                    and entry.compress_type in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED),
                    "Invalid ZIP member")
            yield name, archive.read(entry)


def verified_assets(approval, artifacts, download):
    run = approval["run_id"]
    require(approval["sha"] == SHA and approval["tag"] == TAG, "Wrong candidate target")
    index = {item["name"]: item for item in artifacts}
    require(index.keys() == STAGES.keys() | {"stable-evidence"}
            and len(index) == len(artifacts) == len({a["id"] for a in artifacts}), "Wrong artifact set")
    for item in artifacts:
        origin = item["workflow_run"]
        limit = 131_072 if item["name"] == "stable-evidence" else 250_000_000
        require(origin["id"] == run and origin["head_sha"] == SHA and origin["head_branch"] == "master"
                and origin["repository_id"] == origin["head_repository_id"] == REPO_ID
                and type(item["id"]) is int and item["id"] > 0 and item["expired"] is False
                and type(item["size_in_bytes"]) is int and 0 < item["size_in_bytes"] <= limit,
                "Wrong artifact provenance")
    proof = index.pop("stable-evidence")
    require(proof["id"] == approval["evidence_id"] and proof["digest"] == approval["evidence_digest"],
            "Wrong evidence artifact")
    evidence = dict(members(proof, {"candidate.json"}, download))["candidate.json"]
    root = nightly.TEMP / "downloads"
    root.mkdir()
    for name, (platform, _) in STAGES.items():
        folder = root / name
        folder.mkdir()
        for filename, content in members(index[name], nightly.package_names(platform) | {"manifest.json"}, download):
            if filename == "manifest.json":
                json.loads(content, object_pairs_hook=manifest_object)
            (folder / filename).write_bytes(content)

    metadata = dict(pr=approval["pr"], tag=TAG, notes_digest=approval["notes_digest"])
    if approval["comment"] is not None:
        metadata["comment"] = approval["comment"]
    assets = nightly.verify_packages(STAGES, "stable", source_run=run, **metadata)
    require(evidence == candidate_report(metadata, assets, index.values(), source_run=run),
            "Candidate evidence mismatch")
    return assets
