#!/usr/bin/env python3
"""Create native release artifacts and validate a prepopulated GitHub Release."""
import argparse
import gzip
from hashlib import file_digest, sha256
import json
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tarfile
from tempfile import TemporaryFile
from urllib.parse import quote, unquote
from zipfile import ZipFile

PRODUCT = "soulsteads-acp"
PLATFORMS = {"linux-x86_64": "amd64", "linux-aarch64": "arm64", "macos-arm64": None, "macos-x86_64": None}
SEMVER = re.compile(
    r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
)
CHECKSUM = re.compile(r"([0-9a-f]{64})  ([a-zA-Z0-9_+~.-]+)")
QUALIFICATION = re.compile(r"ACP qualification: run ([1-9][0-9]*) attempt ([1-9][0-9]*)")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
RELEASE_WORKFLOW = ".github/workflows/release.yml"
MANIFEST = "SHA256SUMS"


def payloads(tag, platform):
    names = [f"{PRODUCT}-{tag}-{platform}.tar.gz"]
    if arch := PLATFORMS[platform]:
        upstream, plus, build = tag[1:].partition("+")
        deb_version = upstream.replace("-", "~", 1) + plus + build
        names.append(f"{PRODUCT}_{deb_version}-1_{arch}.deb")
    return names


def expected_names(tag, platform=None):
    return sorted(payloads(tag, platform) if platform else
                  [name for item in PLATFORMS for name in payloads(tag, item)])


def pack(bundle, output, epoch):
    if not bundle.is_dir() or bundle.is_symlink():
        raise ValueError("Expected a real release bundle directory.")
    created = False
    try:
        with output.open("xb") as raw:
            created = True
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=epoch) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as tar:
                    for entry in [bundle, *sorted(bundle.rglob("*"))]:
                        if entry.is_symlink() or not (entry.is_dir() or entry.is_file()):
                            raise ValueError(f"Unexpected bundle entry: {entry.name}")
                        info = tar.gettarinfo(str(entry), arcname=entry.relative_to(bundle.parent).as_posix())
                        info.uid = info.gid = 0
                        info.uname = info.gname = "root"
                        info.mode = 0o755 if entry.is_dir() or info.mode & 0o111 else 0o644
                        info.mtime = epoch
                        info.pax_headers = {}
                        if entry.is_file():
                            with entry.open("rb") as content:
                                tar.addfile(info, content)
                        else:
                            tar.addfile(info)
    except Exception:
        if created:
            output.unlink()
        raise


def generate_checksums(tag, directory, platform=None):
    names = expected_names(tag, platform)
    if {path.name for path in directory.iterdir()} != set(names):
        raise ValueError("Unexpected or missing staged release asset.")
    lines = []
    for name in names:
        path = directory / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
            raise ValueError(f"Expected a nonempty regular file: {name}")
        with path.open("rb") as stream:
            lines.append(f"{file_digest(stream, 'sha256').hexdigest()}  {name}\n")
    with (directory / "SHA256SUMS").open("x", encoding="ascii", newline="\n") as manifest:
        manifest.writelines(lines)


def read_manifest(data, names):
    if not data.endswith(b"\n"):
        raise ValueError("A manifest must end in a newline.")
    rows = [CHECKSUM.fullmatch(row) for row in data.decode("ascii").splitlines()]
    if not all(rows) or [row[2] for row in rows] != names:
        raise ValueError("A manifest must cover each expected payload exactly once in name order.")
    return {row[2]: row[1] for row in rows}


def collect(tag, staging, output, attempt):
    prefixes = {f"acp-{attempt}-{platform}": platform for platform in PLATFORMS}
    if {entry.name for entry in staging.iterdir()} != prefixes.keys():
        raise ValueError("Expected exactly the four native platform artifacts.")
    receipts = {}
    for folder, platform in prefixes.items():
        part = staging / folder
        names = expected_names(tag, platform)
        if part.is_symlink() or not part.is_dir():
            raise ValueError("Expected a regular platform artifact directory.")
        if {entry.name for entry in part.iterdir()} != {*names, "SHA256SUMS"}:
            raise ValueError(f"Unexpected or missing files in {folder}.")
        manifest = part / "SHA256SUMS"
        if manifest.is_symlink() or not manifest.is_file():
            raise ValueError("Expected a regular checksum manifest.")
        for name, digest in read_manifest(manifest.read_bytes(), names).items():
            payload = part / name
            if payload.is_symlink() or not payload.is_file() or not payload.stat().st_size:
                raise ValueError("Expected a regular nonempty payload.")
            with payload.open("rb") as stream:
                if file_digest(stream, "sha256").hexdigest() != digest:
                    raise ValueError(f"Incorrect checksum for {name}.")
            receipts[name] = payload
    output.mkdir()
    for name, payload in receipts.items():
        shutil.copyfile(payload, output / name)
    generate_checksums(tag, output)


def get_json(path):
    return json.loads(subprocess.check_output(["gh", "api", "--hostname", "github.com", path], timeout=30))


def qualification_receipt(body):
    receipts = [line for line in (body or "").splitlines() if line.startswith("ACP qualification:")]
    match = QUALIFICATION.fullmatch(receipts[0]) if len(receipts) == 1 else None
    if not match:
        raise ValueError("Release notes must identify one ACP qualification run and attempt.")
    return tuple(map(int, match.groups()))


def qualified_artifact(repo, commit, run_id, attempt):
    workflow = get_json(f"repos/{repo}/actions/workflows/release.yml")
    if workflow["path"] != RELEASE_WORKFLOW:
        raise ValueError("Qualification workflow is not the native release workflow.")
    run_path = f"repos/{repo}/actions/runs/{run_id}"
    run = get_json(run_path)
    selected = get_json(f"{run_path}/attempts/{attempt}")
    repo_id = selected["repository"]["id"]
    for source in (run, selected):
        if (source["id"] != run_id or source["run_attempt"] != attempt
                or source["workflow_id"] != workflow["id"] or source["path"] != RELEASE_WORKFLOW
                or source["event"] != "workflow_dispatch" or source["head_branch"] != "main"
                or source["head_sha"] != commit or source["status"] != "completed"
                or source["conclusion"] != "success"
                or (source["repository"]["id"], source["repository"]["full_name"]) != (repo_id, repo)
                or (source["head_repository"]["id"], source["head_repository"]["full_name"]) != (repo_id, repo)):
            raise ValueError("Qualification must be the selected successful main release run and current attempt.")

    artifact_name = f"acp-verified-{commit}-attempt-{attempt}"
    listing = get_json(f"{run_path}/artifacts?per_page=100&name={quote(artifact_name, safe='')}")
    artifacts = [item for item in listing["artifacts"] if item["name"] == artifact_name]
    if listing["total_count"] != len(listing["artifacts"]) or len(artifacts) != 1:
        raise ValueError("Expected one exact qualified release aggregate.")
    artifact = artifacts[0]
    origin = artifact["workflow_run"]
    if (artifact["expired"] or artifact["size_in_bytes"] <= 0
            or not DIGEST.fullmatch(artifact.get("digest") or "")
            or (origin["id"], origin["head_sha"], origin["head_branch"],
                origin["repository_id"], origin["head_repository_id"])
            != (run_id, commit, "main", repo_id, repo_id)):
        raise ValueError("Qualified release aggregate is expired or has a mismatched origin or digest.")
    return artifact


def read_qualified_assets(repo, artifact, published, names):
    with TemporaryFile() as archive:
        subprocess.run(
            ["gh", "api", "--hostname", "github.com", "--allow-escape-sequences",
             f"repos/{repo}/actions/artifacts/{artifact['id']}/zip"],
            stdout=archive, timeout=90, check=True,
        )
        if archive.tell() != artifact["size_in_bytes"]:
            raise ValueError("Qualified aggregate size does not match its GitHub receipt.")
        archive.seek(0)
        if "sha256:" + file_digest(archive, "sha256").hexdigest() != artifact["digest"]:
            raise ValueError("Qualified aggregate checksum does not match its GitHub receipt.")
        with ZipFile(archive) as bundle:
            if sorted(bundle.namelist()) != sorted([*names, MANIFEST]):
                raise ValueError("Qualified aggregate must contain exactly six payloads and SHA256SUMS.")
            for entry in bundle.infolist():
                if (stat.S_IFMT(entry.external_attr >> 16) not in {0, stat.S_IFREG}
                        or entry.file_size != published[entry.filename]["size"]):
                    raise ValueError(f"Invalid or mismatched qualified entry: {entry.filename}.")
            manifest_entry = bundle.getinfo(MANIFEST)
            if manifest_entry.file_size > 8192:
                raise ValueError("Qualified checksum manifest is too large.")
            manifest = bundle.read(manifest_entry)
            checksums = read_manifest(manifest, names)
            for name, digest in checksums.items():
                with bundle.open(name) as payload:
                    if file_digest(payload, "sha256").hexdigest() != digest:
                        raise ValueError(f"Qualified payload checksum differs from its manifest: {name}.")
    return manifest, checksums


def verify_published_files(repo, tag, published, names, manifest, checksums):
    expected = {**checksums, MANIFEST: sha256(manifest).hexdigest()}
    for name in [MANIFEST, *names]:
        asset = published[name]
        digest = "sha256:" + expected[name]
        if asset["digest"] != digest:
            raise ValueError(f"Published digest differs from the qualified build: {name}.")
        with TemporaryFile() as content:
            subprocess.run(
                ["curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
                 "--proto-redir", "=https", "--max-time", "45", "--max-filesize", str(asset["size"]),
                 f"https://github.com/{repo}/releases/download/{quote(tag, safe='')}/{quote(name, safe='')}"],
                stdout=content, timeout=50, check=True,
            )
            if content.tell() != asset["size"]:
                raise ValueError(f"Published download size differs from the qualified build: {name}.")
            content.seek(0)
            if "sha256:" + file_digest(content, "sha256").hexdigest() != digest:
                raise ValueError(f"Published download digest differs from the qualified build: {name}.")


def verify_published(tag, repo, release_id, commit):
    if (not re.fullmatch(r"[0-9]+", release_id)
            or not re.fullmatch(r"[a-f0-9]{40}", commit)
            or not re.fullmatch(r"[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+", repo)):
        raise ValueError("Invalid release identity.")
    release = get_json(f"repos/{repo}/releases/{release_id}")
    if (str(release["id"]) != release_id or release["tag_name"] != tag
            or release["draft"] or release["prerelease"] != ("-" in tag.split("+", 1)[0])):
        raise ValueError("The event does not identify the exact release and channel.")
    ref = f"refs/tags/{tag}"
    published = subprocess.check_output(
        ["git", "ls-remote", f"https://github.com/{repo}.git", ref, ref+"^{}"],
        text=True, timeout=25,
    )
    refs = {row.split()[1]: row.split()[0] for row in published.splitlines()}
    if refs.get(ref+"^{}", refs.get(ref)) != commit:
        raise ValueError("The published tag does not peel to the exact tested commit.")
    run_id, attempt = qualification_receipt(release.get("body"))
    artifact = qualified_artifact(repo, commit, run_id, attempt)
    names = expected_names(tag)
    assets = get_json(f"repos/{repo}/releases/{release_id}/assets?per_page=100")
    if sorted(asset["name"] for asset in assets) != sorted([*names, MANIFEST]):
        raise ValueError("Expected six release payloads and SHA256SUMS.")
    named = {asset["name"]: asset for asset in assets}
    expected_url = f"https://github.com/{repo}/releases/download/{tag}/"
    for asset in named.values():
        if (asset["state"] != "uploaded" or asset["size"] <= 0
                or not DIGEST.fullmatch(asset.get("digest") or "")
                or unquote(asset["browser_download_url"]) != expected_url + asset["name"]):
            raise ValueError(f"Missing digest or unexpected release download URL for {asset['name']}.")
    manifest, checksums = read_qualified_assets(repo, artifact, named, names)
    verify_published_files(repo, tag, named, names, manifest, checksums)
    print(f"Verified {repo} {tag} at {commit} against qualification run {run_id} attempt {attempt}: "
          "six existing assets and SHA256SUMS.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    archive = commands.add_parser("archive")
    archive.add_argument("bundle", type=Path)
    archive.add_argument("output", type=Path)
    archive.add_argument("epoch", type=int)
    sums = commands.add_parser("checksums")
    sums.add_argument("tag")
    sums.add_argument("directory", type=Path)
    sums.add_argument("--platform", choices=PLATFORMS)
    aggregate = commands.add_parser("collect")
    aggregate.add_argument("tag")
    aggregate.add_argument("staging", type=Path)
    aggregate.add_argument("output", type=Path)
    aggregate.add_argument("--attempt", type=int, required=True)
    verify = commands.add_parser("verify-published")
    verify.add_argument("tag")
    verify.add_argument("repo")
    verify.add_argument("release_id")
    verify.add_argument("commit")
    args = parser.parse_args()
    if args.command == "archive":
        pack(args.bundle, args.output, args.epoch)
        return
    if not SEMVER.fullmatch(args.tag):
        parser.error("a semantic version tag is required")
    if args.command == "checksums":
        generate_checksums(args.tag, args.directory, args.platform)
    elif args.command == "collect":
        if args.attempt < 1:
            parser.error("a positive workflow attempt is required")
        collect(args.tag, args.staging, args.output, args.attempt)
    else:
        verify_published(args.tag, args.repo, args.release_id, args.commit)


if __name__ == "__main__":
    main()
