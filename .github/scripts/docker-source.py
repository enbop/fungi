"""Bind both Linux archives to one completed publication before building images."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tomllib
import zipfile

REPO = "enbop/fungi"
REPO_ID = 667026379


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def api(path):
    return subprocess.check_output(["gh", "api", f"repos/{REPO}/{path}"])


def public(path):
    return json.loads(subprocess.check_output([
        "curl", "-fsS", "-H", "Cache-Control: no-cache", f"https://api.github.com/repos/{REPO}/{path}"
    ]))


def stable_source(release, assets):
    tag = release["tag_name"]
    ref = public(f"git/ref/tags/{tag}")["object"]
    sha = ref["sha"]
    require(ref["type"] == "commit" and re.fullmatch("[a-f0-9]{40}", sha), "Expected a stable commit tag")
    # The initial image predates /release. Pin the reviewed binaries for this tag only.
    if tag == "v0.8.1":
        require(sha == "16efb360871e2d7d2c524ad1941cef04b189f6d2"
                and assets["fungi-linux-x86_64.tar.gz"]["digest"] ==
                "sha256:f7e314615184bee103ee015d581f09e4bb1e4871a6b565690ef04dfc0c5663a7"
                and assets["fungi-linux-aarch64.tar.gz"]["digest"] ==
                "sha256:c94250a06a89065a495aff2c012ec76a814cfd21b6a57f50fc98baa93496f5bd",
                "Unexpected legacy release")
        return sha, None, 1
    require(release["target_commitish"] == sha and release["body"].strip(), "Wrong stable release")
    page = public("actions/workflows/release-comment.yml/runs?"
                  f"event=issue_comment&head_sha={sha}&status=success&per_page=1")
    require(page["total_count"] == len(page["workflow_runs"]) == 1, "Expected one successful /release")
    return sha, page["workflow_runs"][0]["id"], 1


def snapshot(tag):
    nightly = tag == "nightly"
    require(nightly or re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", tag),
            "Expected a stable version tag or nightly")
    release = public(f"releases/tags/{tag}")
    require(release["tag_name"] == tag and release["prerelease"] is nightly
            and release["draft"] is False and release["published_at"], "Expected a public release")
    assets = {a["name"]: a for a in release["assets"]}
    require(len(assets) == len(release["assets"]) == len({a["id"] for a in assets.values()}) and all(
        a["state"] == "uploaded" and a["size"] > 0 and re.fullmatch("sha256:[a-f0-9]{64}", a["digest"])
        for a in assets.values()), "Invalid release assets")
    if nightly:
        match = re.fullmatch(r"Latest development build from commit ([a-f0-9]{40}) "
                             r"\(Actions run ([1-9][0-9]*), attempt ([1-9][0-9]*)\)", release["body"] or "")
        require(match and release["target_commitish"] == match[1], "Pending or inconsistent Nightly")
        sha, run_id, attempt = match[1], int(match[2]), int(match[3])
    else:
        sha, run_id, attempt = stable_source(release, assets)
    number = None
    if tag != "v0.8.1":
        require(type(run_id) is int and run_id > 0, "Invalid source run ID")
        workflow = "nightly-comment.yml" if nightly else "release-comment.yml"
        run = public(f"actions/runs/{run_id}")
        require(run["id"] == run_id and run["run_attempt"] == attempt and run["head_sha"] == sha
                and run["repository"]["id"] == run["head_repository"]["id"] == REPO_ID
                and run["path"] == f".github/workflows/{workflow}" and run["event"] == "issue_comment"
                and run["head_branch"] == "master" and run["status"] == "completed"
                and run["conclusion"] == "success" and 0 < run["run_number"] < 10**18, "Wrong source run")
        if not nightly:
            require(all((run[key]["login"], run[key]["id"]) == ("Heap-Hop", 62206297)
                        for key in ("actor", "triggering_actor")), "Wrong /release owner")
        number = run["run_number"]
    identity = [release["id"], release["body"], sha, run_id, attempt, number, sorted(
        (a["name"], a["id"], a["size"], a["digest"]) for a in assets.values())]
    return sha, run_id, attempt, assets, digest(json.dumps(identity).encode()), release, number


def verify(tag, *, check_stages=True):
    sha, run_id, attempt, assets, fingerprint, release, number = snapshot(tag)
    nightly = tag == "nightly"
    channel = "nightly" if nightly else "stable"
    cargo = subprocess.check_output(["git", "show", f"{sha}:Cargo.toml"], text=True)
    version = tomllib.loads(cargo)["workspace"]["package"]["version"]
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version), "Unexpected version")
    require(nightly or tag == "v" + version, "Tag and workspace version differ")
    result = dict(revision=sha, version=version, number=number, fingerprint=fingerprint,
                  amd64=assets["fungi-linux-x86_64.tar.gz"]["digest"][7:],
                  arm64=assets["fungi-linux-aarch64.tar.gz"]["digest"][7:])
    if tag == "v0.8.1" or not check_stages:
        return result
    page = json.loads(api(f"actions/runs/{run_id}/artifacts?per_page=100"))
    artifacts = {a["name"]: a for a in page["artifacts"]}
    require(len(artifacts) == len(page["artifacts"]) == page["total_count"]
            == len({a["id"] for a in artifacts.values()}), "Incomplete artifact list")

    def download(name):
        item = artifacts[name]
        source = item["workflow_run"]
        require(item["expired"] is False and item["id"] > 0 and item["size_in_bytes"] > 0
                and source["id"] == run_id and source["head_sha"] == sha
                and source["repository_id"] == source["head_repository_id"] == REPO_ID
                and source["head_branch"] == "master", "Stale or unrelated stage artifact")
        data = api(f"actions/artifacts/{int(item['id'])}/zip")
        require(len(data) == item["size_in_bytes"] and "sha256:" + digest(data) == item["digest"],
                "Actions artifact digest changed")
        return zipfile.ZipFile(io.BytesIO(data))

    metadata = {}
    if nightly:
        with download("publish-started") as marker:
            plan = json.loads(marker.read("publish-started.json"))
        uploaded = plan["assets"]
        require(plan["release_id"] == release["id"] and uploaded.keys() == assets.keys() and all(
            uploaded[n][1:] == [a["size"], a["digest"]] for n, a in assets.items()), "Nightly batch changed")
    else:
        require(len(artifacts) == 6 and len(assets) == 12, "Incomplete /release batch")
        metadata["notes_digest"] = digest(release["body"].encode())

    for platform, machine in (("linux-x86_64", 62), ("linux-aarch64", 183)):
        archive = f"fungi-{platform}.tar.gz"
        name, stage_attempt = "stable-" + platform, 1
        if nightly:
            # A successful stage from an earlier attempt of this run can be reused.
            name = Path(uploaded[archive][0]).parent.name
            stage = re.fullmatch(f"nightly-{platform}-a([1-9][0-9]*)", name)
            require(stage and int(stage[1]) <= attempt, "Unexpected stage")
            stage_attempt = int(stage[1])
        names = {archive, archive + ".sha256"}
        if platform == "linux-x86_64":
            names.add("fungi_daemon.proto")
        files = {n: assets[n]["digest"][7:] for n in names}
        with download(name) as package:
            manifest = json.loads(package.read("manifest.json"))
            if not nightly:
                comment = metadata.setdefault("comment", manifest["comment"])
                require(type(comment) is int and comment > 0, "Missing /release comment")
            expected = dict(repo=REPO, repo_id=REPO_ID, run_id=run_id, attempt=stage_attempt,
                            sha=sha, target=platform, channel=channel, version=version, files=files, **metadata)
            require(manifest == expected, "Stage manifest mismatch")
            data = package.read(archive)
            checksum = package.read(archive + ".sha256")
        require(digest(data) == files[archive] and digest(checksum) == files[archive + ".sha256"]
                and checksum == f"{files[archive]}  {archive}\n".encode(), "Linux checksum mismatch")
        with tarfile.open(fileobj=io.BytesIO(data), mode="r|gz") as tar:
            member = tar.next()
            require(member and member.isfile() and member.name == "fungi" and 0 < member.size < 200_000_000,
                    "Invalid Linux archive")
            binary = tar.extractfile(member).read()
            require(tar.next() is None and len(binary) >= 64 and binary.startswith(b"\x7fELF\x02\x01\x01")
                    and int.from_bytes(binary[16:18], "little") in (2, 3)
                    and int.from_bytes(binary[18:20], "little") == machine
                    and binary.count(b"\0fungi-build-v1:") == 1
                    and f"\0fungi-build-v1:{version}:{channel}:{sha[:12]}\0".encode() in binary,
                    "Wrong Linux executable or build marker")
    require(snapshot(tag)[4] == fingerprint, "Release changed during verification")
    return result


if __name__ == "__main__":
    tag = os.environ["TAG"]
    if len(sys.argv) == 1:
        event = os.environ["GITHUB_EVENT_NAME"]
        require(event == "workflow_dispatch" or (event == "pull_request" and tag != "nightly"), "Wrong event")
        print(json.dumps(verify(tag, check_stages=event == "workflow_dispatch")))
    else:
        current = snapshot(tag)
        require(current[4] == sys.argv[1] and current[0] == sys.argv[2], "Release changed")
