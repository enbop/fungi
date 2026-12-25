"""Validate /release on upstream master and publish one complete, new stable release."""

import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

REPO = "enbop/fungi"
REPO_ID = 667026379
OWNER = "Heap-Hop"
OWNER_ID = 62206297
DESKTOP = ("linux-x86_64", "linux-aarch64", "macos-aarch64", "macos-x86_64", "windows-x86_64")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def api(path, method="GET", data=None):
    upload = isinstance(data, bytes)
    host = "uploads.github.com" if upload else "api.github.com"
    headers = {
        "User-Agent": "fungi-release",
        "Authorization": "Bearer " + os.environ["GH_TOKEN"],
        "Content-Type": "application/octet-stream" if upload else "application/json",
    }
    body = json.dumps(data).encode() if data is not None and not upload else data
    connection = http.client.HTTPSConnection(host, timeout=120)
    try:
        connection.request(method, f"/repos/{REPO}/{path}", body, headers)
        response = connection.getresponse()
        expected = 201 if method == "POST" else 200
        require(response.status == expected, f"{method} {path} returned {response.status}")
        return json.load(response)
    finally:
        connection.close()


def check_owner(user):
    require(user["login"] == OWNER and user["id"] == OWNER_ID, "Unexpected release author")


def authorize(event, sha):
    issue, comment = event["issue"], event["comment"]
    number = issue["number"]
    require(issue["pull_request"] and issue["state"] == "closed", "Expected a closed PR")
    check_owner(event["sender"])
    check_owner(comment["user"])
    require(event["action"] == "created" and comment["body"] == "/release", "Invalid command")

    current = api(f"issues/comments/{comment['id']}")
    check_owner(current["user"])
    require(current["issue_url"] == f"https://api.github.com/repos/{REPO}/issues/{number}"
            and current["id"] == comment["id"] and current["body"] == "/release"
            and current["updated_at"] == current["created_at"] == comment["created_at"] == comment["updated_at"],
            "Comment changed or belongs to another PR")
    pr = api(f"pulls/{number}")
    require(pr["merged"] is True and pr["base"]["ref"] == "master"
            and pr["base"]["repo"]["id"] == REPO_ID and pr["merge_commit_sha"] == sha,
            "Expected the PR merged at the master tip")

    for workflow in ("tests.yml", "android-tests.yml"):
        runs = api(f"actions/workflows/{workflow}/runs?branch=master&event=push&head_sha={sha}&per_page=1")
        require(runs["workflow_runs"], f"Missing {workflow} run")
        run = runs["workflow_runs"][0]
        require(run["head_repository"]["id"] == REPO_ID and run["head_branch"] == "master"
                and run["head_sha"] == sha and run["event"] == "push"
                and run["status"] == "completed" and run["conclusion"] == "success",
                f"{workflow} needs to pass on master at {sha}")
    branch = api("branches/master")
    require(branch["name"] == "master" and branch["commit"]["sha"] == sha, "Master moved")


def require_unused(tag):
    refs = api(f"git/matching-refs/tags/{tag}")
    require(isinstance(refs, list) and all(r["ref"] != f"refs/tags/{tag}" for r in refs),
            f"Tag {tag} already exists")
    # The publisher's write token can also see drafts. A tag lookup alone misses them.
    page = 1
    while True:
        releases = api(f"releases?per_page=100&page={page}")
        require(isinstance(releases, list) and all(r["tag_name"] != tag for r in releases),
                f"Release or draft for {tag} already exists")
        if len(releases) < 100:
            return
        page += 1


def collect_assets(root):
    expected = {}
    for platform in DESKTOP:
        name = f"fungi-{platform}.tar.gz"
        expected[platform] = {name, name + ".sha256"}
    expected["linux-x86_64"].add("fungi_daemon.proto")
    expected["android-aarch64"] = {"fungi-android-aarch64.tar.gz"}

    require({p.name for p in root.iterdir()} == expected.keys(), "Unexpected build set")
    assets = {}
    for platform, names in expected.items():
        folder = root / platform
        require(not folder.is_symlink() and {p.name for p in folder.iterdir()} == names,
                f"Unexpected files for {platform}")
        for name in names:
            path = folder / name
            require(path.is_file() and not path.is_symlink() and path.stat().st_size > 0,
                    f"Missing or empty asset: {name}")
            assets[name] = path
    for name, path in assets.items():
        if name.endswith(".sha256"):
            archive = name.removesuffix(".sha256")
            digest = hashlib.sha256(assets[archive].read_bytes()).hexdigest()
            # Windows sha256sum marks binary files with an asterisk.
            require(path.read_text().split() in ([digest, archive], [digest, "*" + archive]),
                    f"Bad checksum: {name}")
    return assets


def verify_assets(release, expected):
    actual = {a["name"]: (a["size"], a["digest"], a["state"]) for a in release["assets"]}
    require(len(release["assets"]) == len(expected) and actual == expected, "Asset mismatch")


def publish(event, sha, tag, assets):
    ref = f"refs/tags/{tag}"
    # Create only. On failure, leave the reservation and any draft for manual recovery.
    api("git/refs", "POST", {"ref": ref, "sha": sha})
    require(api(f"git/ref/tags/{tag}")["object"]["sha"] == sha, "Tag moved")
    draft = api("releases", "POST", {
        "tag_name": tag, "target_commitish": sha, "name": tag, "draft": True,
        "generate_release_notes": True,
    })
    release = f"releases/{draft['id']}"
    require(draft["draft"] is True and draft["tag_name"] == tag and not draft["assets"],
            "Invalid draft")
    expected = {}
    for name, path in assets.items():
        data = path.read_bytes()
        expected[name] = (len(data), "sha256:" + hashlib.sha256(data).hexdigest(), "uploaded")
        api(f"{release}/assets?name={name}", "POST", data)

    authorize(event, sha)
    require(api(f"git/ref/tags/{tag}")["object"]["sha"] == sha, "Tag moved")
    ready = api(release)
    require(ready["draft"] is True and ready["tag_name"] == tag, "Draft changed")
    verify_assets(ready, expected)
    public = api(release, "PATCH", {"draft": False, "prerelease": False, "make_latest": "true"})
    require(public["draft"] is False and public["tag_name"] == tag, "Publish failed")
    verify_assets(public, expected)


def main():
    env = os.environ
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text())
    require(env["GITHUB_EVENT_NAME"] == "issue_comment" and env["GITHUB_RUN_ATTEMPT"] == "1"
            and env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"] == OWNER
            and env["GITHUB_ACTOR_ID"] == str(OWNER_ID) and env["GITHUB_REPOSITORY"] == REPO
            and event["repository"]["id"] == REPO_ID and event["repository"]["full_name"] == REPO
            and event["repository"]["default_branch"] == "master"
            and env["GITHUB_REF"] == "refs/heads/master", "Invalid release context")
    sha = env["GITHUB_SHA"]
    require(subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == sha,
            "Wrong checkout")
    version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    require(re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version),
            "Expected a stable workspace version X.Y.Z")
    tag = "v" + version
    require(sys.argv[1:] in (["check"], ["publish"]), "Expected check or publish")
    if sys.argv[1] == "publish":
        assets = collect_assets(Path(env["RUNNER_TEMP"]) / "assets")
    authorize(event, sha)
    require_unused(tag)
    print(f"{tag} at {sha} passed preflight")
    if sys.argv[1] == "publish":
        publish(event, sha, tag, assets)


if __name__ == "__main__":
    main()
