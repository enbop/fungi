"""Publish a prebuilt stable release on a signed controller request."""

from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import nightly
import release
from nightly import AUTHOR, OWNER, REPO, REPO_ID, RUN, SHA, api, identity, require
from release import TAG

EVENT = "fungi-stable-publish-v1"
WORKFLOW = ".github/workflows/publish-tag.yml"
PREPARE_ID = 476681171
PREPARE_BLOB = "c85a23b98ea685168168d6ef6efdc3d4bae9e451"


def canonical(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def approval(message, now, notes):
    # A public assertion by the controller. The owner merge and request ledger stay private.
    require(len(message) <= 4096, "Oversized approval")
    doc = json.loads(message)
    require(doc.keys() == {"approval", "signature"} and canonical(doc) == message.encode(),
            "Noncanonical approval")
    data = doc["approval"]
    key = os.environ["CONTROLLER_ED25519"]
    require(re.fullmatch(r"[a-f0-9]{64}", key) and re.fullmatch(r"[a-f0-9]{128}", doc["signature"]),
            "Invalid key or signature")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        # SubjectPublicKeyInfo for a raw Ed25519 public key.
        (root / "key.der").write_bytes(bytes.fromhex("302a300506032b6570032100" + key))
        (root / "message").write_bytes(canonical(data))
        (root / "signature").write_bytes(bytes.fromhex(doc["signature"]))
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                        "-inkey", "key.der", "-in", "message", "-sigfile", "signature"], cwd=root, check=True)
    integers = ("pr", "run_id", "evidence_id", "issued_at", "expires_at", "owner_id", "repo_id")
    if data["comment"] is not None:
        integers += ("comment",)
    require(data.keys() == {"kind", "repo_id", "owner_id", "request_digest", "sha", "tag", "pr", "comment",
                            "run_id", "workflow_blob", "evidence_id", "evidence_digest", "assets_digest",
                            "notes_digest", "issued_at", "expires_at"}
            and data["kind"] == EVENT and data["repo_id"] == REPO_ID and data["owner_id"] == OWNER[1]
            and data["sha"] == SHA and data["tag"] == TAG and data["workflow_blob"] == PREPARE_BLOB
            and data["notes_digest"] == sha256(notes.encode())
            and all(re.fullmatch("sha256:[a-f0-9]{64}", data[k])
                    for k in ("request_digest", "assets_digest", "evidence_digest"))
            and all(type(data[k]) is int and data[k] > 0 for k in integers), "Invalid approval")
    require(data["issued_at"] <= now < data["expires_at"] <= data["issued_at"] + 1800,
            "Approval expired or not yet valid")
    return data


def dispatch():
    env = os.environ
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes())
    sender = event["sender"]
    require(env["STABLE_MODE"] == "dispatch" and env["GITHUB_EVENT_NAME"] == "workflow_dispatch"
            and env["GITHUB_RUN_ATTEMPT"] == "1" and event["inputs"].keys() == {"receipt"}
            and env["GITHUB_WORKFLOW_REF"] == f"{REPO}/{WORKFLOW}@refs/heads/master"
            and env["GITHUB_REPOSITORY"] == event["repository"]["full_name"] == REPO
            and event["repository"]["id"] == REPO_ID and event["repository"]["default_branch"] == "master"
            and env["GITHUB_REF"] == "refs/heads/master" and env["GITHUB_WORKFLOW_SHA"] == SHA
            and env["GITHUB_ACTOR_ID"] == env["CONTROLLER_ID"] == str(sender["id"])
            and sender["type"] == "Bot" and env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"] == sender["login"]
            and subprocess.check_output(["git", "rev-parse", "HEAD", "HEAD:" + release.WORKFLOW],
                                        text=True).splitlines() == [SHA, PREPARE_BLOB], "Untrusted dispatch")
    run = api(f"actions/runs/{RUN}")
    require(run["id"] == RUN and run["head_sha"] == SHA and run["run_attempt"] == 1
            and run["repository"]["id"] == run["head_repository"]["id"] == REPO_ID
            and run["event"] == "workflow_dispatch" and run["head_branch"] == "master" and run["path"] == WORKFLOW
            and identity(run["actor"]) == identity(run["triggering_actor"]) == identity(sender), "Wrong publisher")
    page = api(f"actions/workflows/publish-tag.yml/runs?event=workflow_dispatch&head_sha={SHA}&per_page=100")
    rows = page["workflow_runs"]
    require(len(rows) == page["total_count"] == len({r["id"] for r in rows})
            and any(r["id"] == RUN for r in rows)
            and all(r["run_number"] >= run["run_number"] for r in rows if r["actor"]["id"] == sender["id"]),
            "Repeated dispatch or incomplete history")
    return event["inputs"]["receipt"]


def timestamp(value):
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc).timestamp()


def check_jobs(source):
    jobs = nightly.items(f"actions/runs/{source}/attempts/1/jobs", "jobs")
    expected = {"authorize", "verify-candidate", "publish", *("stage-" + p for p in nightly.PLATFORMS)}
    require(len(jobs) == len(expected) and {j["name"] for j in jobs} == expected, "Wrong preparation jobs")
    for job in jobs:
        name = job["name"]
        require(job["run_id"] == source and job["head_sha"] == SHA and job["run_attempt"] == 1
                and job["status"] == "completed"
                and job["conclusion"] == ("skipped" if name == "publish" else "success"),
                "Missing or unsuccessful required job")
        if name == "publish":
            require(not job["steps"] and not job.get("runner_id"), "Preparation attempted publication")
        elif name != "authorize":
            steps = ["Store candidate evidence"] if name == "verify-candidate" else ["Build stable CLI", "Store stable"]
            for step in steps:
                require([s["conclusion"] for s in job["steps"] if s["name"] == step] == ["success"],
                        "Incomplete preparation step")


def preflight(receipt, notes):
    now = int(time.time())
    data = approval(receipt, now, notes)
    source = data["run_id"]
    run = api(f"actions/runs/{source}")
    actor, event = (OWNER, "workflow_dispatch") if data["comment"] is None else (AUTHOR, "issue_comment")
    require(run["id"] == source and run["workflow_id"] == PREPARE_ID and run["path"] == release.WORKFLOW
            and run["repository"]["id"] == run["head_repository"]["id"] == REPO_ID
            and run["head_branch"] == "master" and run["head_sha"] == SHA and run["run_attempt"] == 1
            and run["event"] == event and identity(run["actor"]) == identity(run["triggering_actor"]) == actor
            and run["status"] == "completed" and run["conclusion"] == "success"
            and timestamp(run["created_at"]) <= timestamp(run["updated_at"]) <= data["issued_at"]
            and data["expires_at"] <= timestamp(run["created_at"]) + 48 * 3600,
            "Wrong or stale preparation")
    release.check_target(data["pr"], run["created_at"])
    check_jobs(source)
    artifacts = nightly.items(f"actions/runs/{source}/artifacts", "artifacts")
    require(len(artifacts) == 7 and all(not a["expired"] and timestamp(a["expires_at"]) > data["expires_at"]
                                        for a in artifacts), "Incomplete or expiring artifacts")
    snapshot = sha256(canonical(sorted((a["name"], a["id"], a["digest"]) for a in artifacts)))
    return data, artifacts, snapshot


def download(artifact_id):
    # Only the read-only verifier downloads original archives. Never log signed redirect URLs.
    with subprocess.Popen(["gh", "api", f"repos/{REPO}/actions/artifacts/{artifact_id}/zip"],
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        content = proc.stdout.read(250_000_001)
        if len(content) > 250_000_000:
            proc.kill()
            raise SystemExit("Oversized artifact")
        require(proc.wait() == 0, "Artifact unavailable")
        return content


def check_assets(data, assets):
    receipt = {name: dict(size=size, digest=digest) for name, (_, size, digest) in assets.items()}
    require("sha256:" + sha256(canonical(receipt)) == data["assets_digest"], "Asset set differs from approval")


def main(command):
    require(re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", TAG), "Bad stable version")
    notes = release.stable_notes(nightly.VERSION)
    receipt = dispatch()
    data, artifacts, snapshot = preflight(receipt, notes)
    folder = nightly.TEMP / "verified"
    if command == "verify":
        release.available()
        from candidate_assets import verified_assets
        assets = verified_assets(data, artifacts, download)
        check_assets(data, assets)
        folder.mkdir()
        for name, (path, _, _) in assets.items():
            shutil.copyfile(path, folder / name)
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print("snapshot=" + snapshot, file=output)
        return
    require(command == "publish" and snapshot == os.environ["SNAPSHOT"], "Preparation artifacts changed")
    names = set().union(*(nightly.package_names(p) for p in nightly.PLATFORMS))
    require({p.name for p in folder.iterdir()} == names and not folder.is_symlink()
            and all(p.is_file() and not p.is_symlink() and 0 < p.stat().st_size <= 250_000_000
                    for p in folder.iterdir()), "Wrong transfer files")
    assets = {n: (folder / n, (folder / n).stat().st_size, "sha256:" + nightly.digest(folder / n)) for n in names}
    check_assets(data, assets)

    def reauthorize():
        current, _, latest = preflight(receipt, notes)
        require(current == data and latest == snapshot, "Authorization changed")

    def before_write():
        release.check_master()
        require(data["issued_at"] <= time.time() < data["expires_at"], "Approval expired before write")

    release.publish(assets, notes, reauthorize=reauthorize, before_write=before_write)


if __name__ == "__main__":
    main(sys.argv[1])
