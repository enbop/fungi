"""Stage one nightly per platform. Only the serialized publisher writes the release."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib

REPO, REPO_ID = "enbop/fungi", 667026379
AUTHOR = ("enbop-dev", 274148099)
PENDING = "fungi-nightly-publication"
OWNER = ("Heap-Hop", 62206297)
PLATFORMS = ("linux-x86_64", "linux-aarch64", "macos-aarch64", "macos-x86_64",
             "windows-x86_64", "android-aarch64")
PROTO = Path("crates/daemon-grpc/proto/fungi_daemon.proto")
SHA = os.environ["GITHUB_SHA"]
RUN = int(os.environ["GITHUB_RUN_ID"])
ATTEMPT = int(os.environ["GITHUB_RUN_ATTEMPT"])
RUN_PATH = f"actions/runs/{RUN}"
TEMP = Path(os.environ["RUNNER_TEMP"])
VERSION = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def api(path, *args):
    output = subprocess.check_output(["gh", "api", f"repos/{REPO}/{path}", *args])
    return json.loads(output)


def items(path, key):
    page = 1
    rows = []
    while True:
        result = api(f"{path}?per_page=100&page={page}")
        batch = result[key]
        require(isinstance(batch, list) and batch, f"Missing {key} page {page}")
        rows.extend(batch)
        if len(batch) < 100 or len(rows) >= result["total_count"]:
            break
        page += 1
    require(len({r["id"] for r in rows}) == len(rows) == result["total_count"],
            f"Incomplete or duplicate {key}")
    return rows


def identity(user):
    return user["login"], user["id"]


def jobs(attempt):
    result = {}
    for job in items(f"{RUN_PATH}/attempts/{attempt}/jobs", "jobs"):
        require(job["run_id"] == RUN and job["run_attempt"] == attempt
                and job["head_sha"] == SHA and job["name"] not in result, "Invalid job history")
        result[job["name"]] = job
    return result


def authorize():
    env = os.environ
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text())
    issue, comment = event["issue"], event["comment"]
    require(env["GITHUB_EVENT_NAME"] == "issue_comment" and event["action"] == "created"
            and env["GITHUB_REPOSITORY"] == event["repository"]["full_name"] == REPO
            and event["repository"]["id"] == REPO_ID and event["repository"]["default_branch"] == "master"
            and env["GITHUB_REF"] == "refs/heads/master" and issue["pull_request"] and issue["state"] == "closed"
            and (env["GITHUB_ACTOR"], int(env["GITHUB_ACTOR_ID"])) == AUTHOR
            and identity(event["sender"]) == identity(comment["user"]) == AUTHOR
            and comment["body"] == "/nightly", "Invalid nightly request")

    run = api(RUN_PATH)
    trigger = identity(run["triggering_actor"])
    require(run["id"] == RUN and run["run_attempt"] == ATTEMPT and run["head_sha"] == SHA
            and run["repository"]["id"] == run["head_repository"]["id"] == REPO_ID
            and run["path"] == ".github/workflows/nightly-comment.yml"
            and run["head_branch"] == "master" and run["event"] == "issue_comment"
            and identity(run["actor"]) == AUTHOR and trigger[0] == env["GITHUB_TRIGGERING_ACTOR"]
            and (trigger == AUTHOR or (ATTEMPT > 1 and trigger == OWNER)), "Unauthorized attempt")
    if ATTEMPT > 1:
        original = jobs(1)["authorize"]
        require(original["status"] == "completed" and original["conclusion"] == "success",
                "First attempt was not authorized")

    current = api(f"issues/comments/{comment['id']}")
    number = issue["number"]
    require(current["issue_url"] == f"https://api.github.com/repos/{REPO}/issues/{number}"
            and current["id"] == comment["id"] and identity(current["user"]) == AUTHOR
            and current["body"] == "/nightly" and current["updated_at"] == current["created_at"]
            == comment["created_at"] == comment["updated_at"], "Comment changed")
    pr = api(f"pulls/{number}")
    require(pr["merged"] is True and pr["base"]["repo"]["id"] == REPO_ID
            and pr["base"]["ref"] == "master" and pr["merge_commit_sha"] == SHA, "Wrong merged PR")
    for workflow in ("tests.yml", "android-tests.yml"):
        page = api(f"actions/workflows/{workflow}/runs?branch=master&event=push&head_sha={SHA}&per_page=1")
        require(page["workflow_runs"], f"Missing {workflow}")
        test = page["workflow_runs"][0]
        require(test["head_repository"]["id"] == REPO_ID and test["head_branch"] == "master"
                and test["head_sha"] == SHA and test["event"] == "push"
                and test["status"] == "completed" and test["conclusion"] == "success", f"Check {workflow}")
    branch = api("branches/master")
    require(branch["name"] == "master" and branch["commit"]["sha"] == SHA, "Master moved")


def select_attempts():
    selected = {}
    # GitHub can copy successful jobs into later attempts with new IDs and run_attempt
    # but the same runner and execution times. A real retry replaces the prior result.
    for attempt in range(1, ATTEMPT + 1):
        history = jobs(attempt)
        require(set(history) == {"authorize", "publish", *("stage-" + p for p in PLATFORMS)},
                "Unexpected jobs")
        require(history["authorize"]["conclusion"] == "success", "Authorization failed")
        publisher = history["publish"]
        if attempt < ATTEMPT:
            require(publisher["status"] == "completed" and publisher["conclusion"] in ("skipped", "cancelled")
                    and publisher["runner_id"] in (None, 0) and publisher["runner_name"] in (None, "")
                    and publisher["steps"] == [], "Publisher already started; inspect the release manually")
        for platform in PLATFORMS:
            job = history["stage-" + platform]
            require(job["status"] == "completed", "Stage still running")
            if job["conclusion"] != "success":
                selected.pop(platform, None)
                continue
            execution = (job["runner_id"], job["started_at"], job["completed_at"])
            require(all(execution) and any(step["name"] == "Store nightly" and step["conclusion"] == "success"
                                          for step in job["steps"]), "Missing successful upload")
            if platform not in selected or execution != selected[platform][0]:
                selected[platform] = (execution, attempt)
    require(len(selected) == len(PLATFORMS), "Incomplete latest stages")
    return {platform: attempt for platform, (_, attempt) in selected.items()}


def select():
    attempts = select_attempts()
    names = {f"nightly-{p}-a{n}": (p, n) for p, n in attempts.items()}
    found = {}
    for artifact in items(f"{RUN_PATH}/artifacts", "artifacts"):
        name = artifact["name"]
        require(name != "publish-started", "Publication already attempted")
        if name not in names:
            require(any(name == f"nightly-{p}-a{n}" for p in PLATFORMS for n in range(1, attempts[p])),
                    "Unexpected artifact")
            continue
        run = artifact["workflow_run"]
        require(name not in found and run["id"] == RUN and run["head_sha"] == SHA
                and run["repository_id"] == run["head_repository_id"] == REPO_ID
                and run["head_branch"] == "master" and artifact["expired"] is False
                and artifact["size_in_bytes"] > 0 and re.fullmatch("sha256:[a-f0-9]{64}", artifact["digest"]),
                f"Invalid artifact {name}")
        found[name] = str(int(artifact["id"]))
    require(found.keys() == names.keys(), "Missing selected artifacts")
    (TEMP / "selection.json").write_text(json.dumps(names))
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print("ids=" + ",".join(found.values()), file=output)


def executable(platform):
    return {"windows-x86_64": "fungi.exe", "android-aarch64": "libfungi.so"}.get(platform, "fungi")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def package_names(platform):
    archive = f"fungi-{platform}.tar.gz"
    names = {archive}
    if platform != "android-aarch64":
        names.add(archive + ".sha256")
    if platform == "linux-x86_64":
        names.add(PROTO.name)
    return names


def manifest(folder, platform, attempt, channel="nightly", *, source_run=RUN, **metadata):
    names = package_names(platform)
    return dict(repo=REPO, repo_id=REPO_ID, run_id=source_run, attempt=attempt, sha=SHA,
                target=platform, channel=channel, version=VERSION, **metadata,
                files={name: digest(folder / name) for name in names})


def package(channel="nightly", **metadata):
    platform = os.environ["PLATFORM"]
    require(platform in PLATFORMS and os.environ["FUNGI_DIST_CHANNEL"] == channel, "Bad target")
    folder = TEMP / "package"
    folder.mkdir()
    archive = folder / f"fungi-{platform}.tar.gz"
    binary = "fungi.exe" if platform == "windows-x86_64" else "fungi"
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(Path("target") / os.environ["TARGET"] / "release" / binary, arcname=executable(platform))
    if platform != "android-aarch64":
        (folder / (archive.name + ".sha256")).write_bytes(f"{digest(archive)}  {archive.name}\n".encode())
    if platform == "linux-x86_64":
        shutil.copyfile(PROTO, folder / PROTO.name)
    (folder / "manifest.json").write_text(json.dumps(manifest(folder, platform, ATTEMPT, channel, **metadata)))


def check_executable(platform, binary):
    # Check 64-bit little-endian headers without executing downloaded artifacts.
    arm = platform.endswith("-aarch64")
    if platform.startswith(("linux-", "android-")):
        machine = int.from_bytes(binary[18:20], "little")
        valid = (len(binary) >= 64 and binary.startswith(b"\x7fELF\x02\x01\x01")
                 and int.from_bytes(binary[16:18], "little") in (2, 3)
                 and machine == (183 if arm else 62))
    elif platform.startswith("macos-"):
        cpu = int.from_bytes(binary[4:8], "little")
        valid = (len(binary) >= 32 and binary.startswith(b"\xcf\xfa\xed\xfe")
                 and cpu == (0x0100000C if arm else 0x01000007)
                 and int.from_bytes(binary[12:16], "little") == 2)
    else:
        offset = int.from_bytes(binary[60:64], "little")
        valid = (platform == "windows-x86_64" and binary.startswith(b"MZ")
                 and 64 <= offset <= len(binary) - 26
                 and binary[offset:offset + 6] == b"PE\0\0\x64\x86"
                 and binary[offset + 24:offset + 26] == b"\x0b\x02")
    require(valid, f"Wrong executable format or architecture for {platform}")


def check_build_marker(binary, channel="nightly"):
    marker = f"\0fungi-build-v1:{VERSION}:{channel}:{SHA[:12]}\0".encode()
    require(marker in binary and (channel == "nightly" or binary.count(b"\0fungi-build-v1:") == 1),
            "Unexpected build marker")


def verify():
    names = json.loads((TEMP / "selection.json").read_text())
    return verify_packages(names, "nightly")


def verify_packages(names, channel, *, source_run=RUN, **metadata):
    root = TEMP / "downloads"
    require({p.name for p in root.iterdir()} == names.keys(), "Unexpected download set")
    assets = {}
    for name, (platform, attempt) in names.items():
        folder = root / name
        require(not folder.is_symlink() and all(p.is_file() and not p.is_symlink() and p.stat().st_size > 0
                                                for p in folder.iterdir()), f"Invalid files in {name}")
        expected = manifest(folder, platform, attempt, channel, source_run=source_run, **metadata)
        require(json.loads((folder / "manifest.json").read_text()) == expected
                and {p.name for p in folder.iterdir()} == set(expected["files"]) | {"manifest.json"},
                f"Manifest mismatch for {name}")
        archive = folder / f"fungi-{platform}.tar.gz"
        if platform != "android-aarch64":
            require((folder / (archive.name + ".sha256")).read_text().split() == [digest(archive), archive.name],
                    "Invalid checksum")
        if platform == "linux-x86_64":
            require((folder / PROTO.name).read_bytes() == PROTO.read_bytes(), "Invalid proto")
        with tarfile.open(archive, "r|gz") as tar:
            member = tar.next()
            require(member.isfile() and member.name == executable(platform)
                    and 0 < member.size < 200_000_000, "Unexpected archive member")
            binary = tar.extractfile(member).read()
            check_executable(platform, binary)
            check_build_marker(binary, channel)
            require(tar.next() is None, "Unexpected extra archive member")
        for filename, checksum in expected["files"].items():
            assets[filename] = (str(folder / filename), (folder / filename).stat().st_size, "sha256:" + checksum)
    require(len(assets) == 12, "Incomplete release")
    return assets


def nightly():
    release = api("releases/tags/nightly")
    require(release["tag_name"] == "nightly" and release["prerelease"] is True
            and release["draft"] is False and release["immutable"] is False, "Expected mutable nightly")
    return release


def require_idle(release):
    require(PENDING not in (release["body"] or "").casefold(),
            "Nightly publication pending; inspect and reconcile the release manually")


def set_body(release_id, body, *fields):
    api(f"releases/{release_id}", "--method", "PATCH", "-f", f"body={body}", *fields)
    current = nightly()
    require(current["id"] == release_id and current["body"] == body, "Nightly notes changed")
    return current


def check_uploaded(release, assets):
    actual = {a["name"]: [a["size"], a["digest"], a["state"]] for a in release["assets"]}
    require(len(release["assets"]) == len(assets)
            and actual == {n: [size, sha, "uploaded"] for n, (_, size, sha) in assets.items()},
            "Partial nightly; inspect assets before any further release")


def publish(marker):
    plan = json.loads(marker.read_text())
    assets = plan["assets"]
    require(assets == {name: list(info) for name, info in verify().items()}, "Staged files changed")
    release_id = plan["release_id"]
    release = nightly()
    require(release["id"] == release_id, "Nightly changed")
    require_idle(release)

    # Mutable uploads are not atomic. Leave the guard in place on failure so even
    # a different queued run cannot overwrite evidence before manual recovery.
    pending = f"<!-- {PENDING}: pending run={RUN} attempt={ATTEMPT} sha={SHA} -->"
    guarded = (release["body"] or "") + "\n\n" + pending
    set_body(release_id, guarded)
    subprocess.run(["gh", "release", "upload", "nightly", "--repo", REPO, "--clobber",
                    *(item[0] for item in assets.values())], check=True)
    result = nightly()
    require(result["id"] == release_id and result["body"] == guarded, "Nightly guard changed")
    check_uploaded(result, assets)

    # Keep the existing tag. Verify the new notes and assets before clearing the guard.
    notes = f"Latest development build from commit {SHA} (Actions run {RUN}, attempt {ATTEMPT})"
    current = set_body(release_id, notes + "\n\n" + pending, "-f", f"target_commitish={SHA}")
    check_uploaded(current, assets)
    set_body(release_id, notes)


def main(command):
    require(subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == SHA, "Wrong checkout")
    if command == "package":
        return package()
    marker = TEMP / "publish-started.json"
    if command == "verify":
        assets = verify()
        release = nightly()
        require_idle(release)
        require({asset["name"] for asset in release["assets"]} <= assets.keys(), "Unknown nightly assets")
        marker.write_text(json.dumps(dict(release_id=release["id"], assets=assets)))
        return
    authorize()
    if command == "select":
        select()
    elif command == "publish":
        publish(marker)
    else:
        require(command == "authorize", "Unknown command")


if __name__ == "__main__":
    main(sys.argv[1])
