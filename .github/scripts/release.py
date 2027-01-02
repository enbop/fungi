"""Verify stable candidates. Only owner comments can request publication."""

import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from nightly import (AUTHOR, OWNER, PLATFORMS, REPO, REPO_ID, RUN, SHA, VERSION, api, identity,
                     package, require, verify_packages)

WORKFLOW = ".github/workflows/release-comment.yml"
TAG = "v" + VERSION
STAGES = {"stable-" + target: (target, 1) for target in PLATFORMS}


def unedited(node, command):
    # REST timestamps have second precision. An edit and revert can share one.
    query = "query($id:ID!){node(id:$id){... on IssueComment{body lastEditedAt}}}"
    response = subprocess.check_output(["gh", "api", "graphql", "-f", f"query={query}", "-f", f"id={node}"])
    return json.loads(response)["data"]["node"] == {"body": command, "lastEditedAt": None}


def authorize_comment(event, actor, command):
    env = os.environ
    issue, comment = event["issue"], event["comment"]
    require(env["GITHUB_RUN_ATTEMPT"] == "1" and env["GITHUB_EVENT_NAME"] == "issue_comment"
            and event["action"] == "created" and env["GITHUB_REF"] == "refs/heads/master"
            and env["GITHUB_REPOSITORY"] == event["repository"]["full_name"] == REPO
            and event["repository"]["id"] == REPO_ID and event["repository"]["default_branch"] == "master"
            and issue["pull_request"] and issue["state"] == "closed"
            and (env["GITHUB_ACTOR"], int(env["GITHUB_ACTOR_ID"])) == actor
            and env["GITHUB_TRIGGERING_ACTOR"] == actor[0]
            and identity(event["sender"]) == identity(comment["user"]) == actor
            and comment["body"] == command, "Unauthorized request")
    run = api(f"actions/runs/{RUN}")
    require(run["id"] == RUN and run["run_attempt"] == 1 and run["head_sha"] == SHA
            and run["repository"]["id"] == run["head_repository"]["id"] == REPO_ID
            and run["path"] == WORKFLOW and run["event"] == "issue_comment" and run["head_branch"] == "master"
            and identity(run["actor"]) == identity(run["triggering_actor"]) == actor, "Wrong workflow run")
    current = api(f"issues/comments/{comment['id']}")
    number = issue["number"]
    require(current["issue_url"] == comment["issue_url"] == f"https://api.github.com/repos/{REPO}/issues/{number}"
            and current["id"] == comment["id"] and identity(current["user"]) == actor
            and current["body"] == command and current["updated_at"] == current["created_at"]
            == comment["created_at"] == comment["updated_at"] and unedited(current["node_id"], command), "Comment changed")
    check_target(number, current["created_at"])
    return run


def authorize():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
    authorize_comment(event, OWNER, "/release")


def check_proposal(event):
    run = authorize_comment(event, AUTHOR, "/prepare-release")
    # A deleted comment must not grant another build. Fail closed on incomplete run history.
    title = f"/prepare-release PR {event['issue']['number']} at {SHA}"
    page = api(f"actions/workflows/release-comment.yml/runs?event=issue_comment&head_sha={SHA}"
               f"&actor={AUTHOR[0]}&per_page=100")
    rows = page["workflow_runs"]
    require(len({r["id"] for r in rows}) == len(rows) == page["total_count"]
            and any(r["id"] == RUN and r["display_title"] == title for r in rows),
            "Incomplete proposal history")
    require(run["display_title"] == title and all(r["run_number"] >= run["run_number"] for r in rows
                                                if r["display_title"] == title), "Duplicate proposal")


def check_target(number, requested_at):
    pr = api(f"pulls/{number}")
    require(pr["merged"] is True and pr["base"]["repo"]["id"] == REPO_ID
            and pr["base"]["ref"] == "master" and pr["merge_commit_sha"] == SHA
            and pr["merged_at"] <= requested_at, "Wrong merged PR")
    for workflow in ("tests.yml", "android-tests.yml"):
        page = api(f"actions/workflows/{workflow}/runs?branch=master&event=push&head_sha={SHA}&per_page=1")
        require(page["workflow_runs"], f"Missing push {workflow}")
        test = page["workflow_runs"][0]
        require(test["repository"]["id"] == test["head_repository"]["id"] == REPO_ID
                and test["path"] == f".github/workflows/{workflow}"
                and test["head_branch"] == "master" and test["head_sha"] == SHA and test["event"] == "push"
                and test["status"] == "completed" and test["conclusion"] == "success", f"Check {workflow}")
    check_master()


def check_master():
    branch = api("branches/master")
    require(branch["name"] == "master" and branch["commit"]["sha"] == SHA, "Master moved")
    require(branch.get("protected") is True, "Enable branch protection on master for stable builds")


def check_candidate(event):
    env = os.environ
    require(env["GITHUB_REF"] == "refs/heads/master"
            and env["GITHUB_REPOSITORY"] == event["repository"]["full_name"] == REPO
            and event["repository"]["id"] == REPO_ID and event["repository"]["default_branch"] == "master"
            and (env["GITHUB_ACTOR"], int(env["GITHUB_ACTOR_ID"])) == OWNER
            and env["GITHUB_TRIGGERING_ACTOR"] == OWNER[0] and identity(event["sender"]) == OWNER,
            "Unauthorized candidate")
    run = api(f"actions/runs/{RUN}")
    require(run["id"] == RUN and run["run_attempt"] == 1 and run["head_sha"] == SHA
            and run["repository"]["id"] == run["head_repository"]["id"] == REPO_ID
            and run["path"] == WORKFLOW and run["event"] == "workflow_dispatch" and run["head_branch"] == "master"
            and identity(run["actor"]) == identity(run["triggering_actor"]) == OWNER, "Wrong candidate run")
    check_target(int(event["inputs"]["pr"]), run["created_at"])


def stable_notes(version):
    changelog = Path("CHANGELOG.md").read_text(encoding="utf-8")
    heading = re.compile(r"\[" + re.escape(version) + r"\](?: - \d{4}-\d{2}-\d{2})?[ \t]*")
    fence = None
    collecting = False
    matches = []
    for line in changelog.split("\n"):
        if fence:
            closer = re.fullmatch(r" {0,3}(`+|~+)[ \t]*", line)
            if closer and closer[1].startswith(fence):
                fence = None
        elif opener := re.fullmatch(r" {0,3}(?:(`{3,})[^`]*|(~{3,}).*)", line):
            fence = opener[1] or opener[2]
        elif title := re.match(r"##[ \t]+(.*)", line):
            collecting = heading.fullmatch(title[1]) is not None
            if collecting:
                matches.append([])
            continue
        if collecting:
            matches[-1].append(line)
    body = "\n".join(matches[0]).strip("\n") if len(matches) == 1 else ""
    require(body.strip(), f"Expected one nonempty CHANGELOG.md section for {version}")
    return body + "\n"


def stage_artifacts():
    page = api(f"actions/runs/{RUN}/artifacts?per_page=100")
    ids = {}
    for artifact in page["artifacts"]:
        run = artifact["workflow_run"]
        require(run["id"] == RUN and run["head_sha"] == SHA and run["head_branch"] == "master"
                and run["repository_id"] == run["head_repository_id"] == REPO_ID
                and type(artifact["id"]) is int and artifact["id"] > 0
                and artifact["expired"] is False and artifact["size_in_bytes"] > 0
                and re.fullmatch(r"sha256:[0-9a-f]{64}", artifact["digest"]), "Wrong artifact provenance")
        ids[artifact["name"]] = str(int(artifact["id"]))
    require(ids.keys() == STAGES.keys()
            and len(ids) == len(set(ids.values())) == len(page["artifacts"]) == page["total_count"],
            "Expected just six stage artifacts")
    return sorted(page["artifacts"], key=lambda item: item["id"])


def available(draft_id=None):
    refs = api("git/matching-refs/tags/v")
    require(isinstance(refs, list), "Invalid tag list")
    previous = {r["ref"].removeprefix("refs/tags/") for r in refs
                if draft_id is None or r["ref"] != f"refs/tags/{TAG}"}
    # The publisher repeats this check with write access so it can also see drafts.
    page = 1
    while True:
        rows = api(f"releases?per_page=100&page={page}")
        require(isinstance(rows, list), "Invalid release list")
        for row in rows:
            if draft_id is None or row["id"] != draft_id:
                previous.add(row["tag_name"])
        if len(rows) < 100:
            break
        page += 1
    current = tuple(map(int, VERSION.split(".")))
    for tag in previous:
        if re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
            require(current > tuple(map(int, tag[1:].split("."))),
                    f"Stable version must be newer than existing tag, release or draft {tag}")


def write(path, body, method="POST"):
    # Send stable writes exactly once, without following redirects or retrying uploads.
    upload = isinstance(body, bytes)
    host = "uploads.github.com" if upload else "api.github.com"
    headers = {"User-Agent": "fungi-release", "Authorization": "Bearer " + os.environ["GH_TOKEN"],
               "Content-Type": "application/octet-stream" if upload else "application/json"}
    connection = http.client.HTTPSConnection(host, timeout=180)
    try:
        connection.request(method, f"/repos/{REPO}/{path}", body if upload else json.dumps(body), headers)
        response = connection.getresponse()
        require(response.status == (201 if method == "POST" else 200), f"{method} {path} returned {response.status}")
        return json.load(response)
    finally:
        connection.close()


def publish(assets, notes, *, reauthorize=authorize, before_write=None):
    ref = f"refs/tags/{TAG}"

    def check_tag():
        current = api("git/ref/tags/" + TAG)
        require(current["ref"] == ref and current["object"]["type"] == "commit"
                and current["object"]["sha"] == SHA, "Stable tag moved")

    def check_release(current, draft):
        require(current["id"] == created["id"] and current["tag_name"] == TAG
                and current["draft"] is draft and current["prerelease"] is False
                and current["body"] == notes, "Stable release changed")
        actual = {a["name"]: (a["size"], a["digest"], a["state"]) for a in current["assets"]}
        ids = {a["name"]: a["id"] for a in current["assets"]}
        require(len(current["assets"]) == len(set(ids.values())) == len(assets)
                and actual == {name: (size, digest, "uploaded") for name, (_, size, digest) in assets.items()},
                "Asset mismatch")
        return ids

    reauthorize()
    available()
    if before_write:
        before_write()
    # Reserve once. Leave the tag and any draft for manual recovery on failure.
    write("git/refs", {"ref": ref, "sha": SHA})
    check_tag()
    if before_write:
        before_write()
    created = write("releases", {"tag_name": TAG, "target_commitish": SHA, "name": TAG,
                                 "draft": True, "body": notes})
    require(created["tag_name"] == TAG and created["draft"] is True and created["prerelease"] is False
            and created["body"] == notes and not created["assets"], "Invalid draft")
    path = f"releases/{int(created['id'])}"
    for name, (source, size, digest) in assets.items():
        data = Path(source).read_bytes()
        require(len(data) == size and "sha256:" + hashlib.sha256(data).hexdigest() == digest, "Staged asset changed")
        write(f"{path}/assets?name={name}", data)

    reauthorize()
    available(created["id"])
    uploaded = check_release(api(path), True)
    check_tag()
    if before_write:
        before_write()
    public = write(path, {"draft": False, "prerelease": False, "make_latest": "true"}, "PATCH")
    require(check_release(public, False) == uploaded, "Published assets changed")
    check_tag()
    # The tap updater reads latest. Never dispatch for a different release.
    require(check_release(api("releases/latest"), False) == uploaded, "Latest assets changed")


def candidate_evidence(metadata):
    from nightly import TEMP
    assets = verify_packages(STAGES, "stable", **metadata)
    artifacts = stage_artifacts()
    require(os.environ["STAGE_IDS"] == ",".join(str(a["id"]) for a in artifacts), "Stage selection changed")
    (TEMP / "candidate.json").write_bytes(candidate_report(metadata, assets, artifacts))


def candidate_report(metadata, assets, artifacts, source_run=RUN):
    from nightly import TEMP
    stages = {}
    for artifact in artifacts:
        name = artifact["name"]
        manifest = TEMP / "downloads" / name / "manifest.json"
        stages[name] = dict(id=artifact["id"], digest=artifact["digest"],
                            manifest_sha256=hashlib.sha256(manifest.read_bytes()).hexdigest())
    report = dict(schema=1, repo=REPO, repo_id=REPO_ID, run_id=source_run, attempt=1, sha=SHA, channel="stable",
                  version=VERSION, **metadata, stages=stages,
                  assets={name: dict(size=size, digest=digest) for name, (_, size, digest) in assets.items()})
    return json.dumps(report, sort_keys=True, separators=(",", ":")).encode()


def main(command):
    require(os.environ["GITHUB_RUN_ATTEMPT"] == "1"
            and subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == SHA,
            "Wrong attempt or checkout")
    require(re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", VERSION),
            "Expected a stable workspace version X.Y.Z")
    notes = stable_notes(VERSION)
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
    dispatch = os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch"
    proposal = os.environ["GITHUB_EVENT_NAME"] == "issue_comment" and event["comment"]["body"] == "/prepare-release"
    candidate = dispatch or proposal
    metadata = dict(notes_digest=hashlib.sha256(notes.encode()).hexdigest())
    if candidate:
        require(command in ("check", "package", "select", "verify"), "Candidates cannot publish")
    if dispatch:
        inputs = event["inputs"]
        require(inputs.keys() == {"pr", "tag", "sha"} and inputs["tag"] == TAG and inputs["sha"] == SHA
                and re.fullmatch(r"[1-9][0-9]{0,9}", inputs["pr"]), "Unexpected candidate target")
        metadata.update(pr=int(inputs["pr"]), tag=TAG)
    else:
        metadata.update(comment=event["comment"]["id"])
        if proposal:
            metadata.update(pr=event["issue"]["number"], tag=TAG)
    if command == "package":
        return package("stable", **metadata)
    if proposal:
        check_proposal(event)
    elif dispatch:
        check_candidate(event)
    else:
        authorize()
    if candidate or command == "check":
        available()
    if command == "check":
        return
    if command == "select":
        ids = ",".join(str(a["id"]) for a in stage_artifacts())
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print("ids=" + ids, file=output)
    elif command == "verify" and candidate:
        candidate_evidence(metadata)
    elif command == "publish" and not candidate:
        publish(verify_packages(STAGES, "stable", **metadata), notes)
    else:
        raise ValueError("Unknown command")


if __name__ == "__main__":
    main(sys.argv[1])
