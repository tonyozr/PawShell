import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

tag = os.environ["GITHUB_REF_NAME"]
repo = os.environ["GITHUB_REPOSITORY"]
files = [Path(path) for path in sys.argv[1:]]
endpoint = f"repos/{repo}/releases"
response = subprocess.run(
    ["gh", "api", "--include", f"{endpoint}/tags/{tag}"], capture_output=True, text=True
)
headers, _, body = response.stdout.partition("\n\n")
if response.returncode:
    if not re.match(r"^HTTP/\S+ 404\b", headers):
        sys.exit(response.stderr or f"Release lookup failed: {headers}")
    subprocess.run(["gh", "release", "create", tag, *files, "--repo", repo,
                    "--verify-tag", "--title", f"PawShell {tag}", "--generate-notes"], check=True)
else:
    release = json.loads(body)
    pages = json.loads(subprocess.check_output(
        ["gh", "api", "--paginate", "--slurp", f"{endpoint}/{release['id']}/assets"]
    ))
    assets = {a["name"]: a for page in pages for a in page}
    missing = []
    for path in files:
        if path.name not in assets:
            missing.append(path)
            continue
        with path.open("rb") as stream:
            digest = "sha256:" + hashlib.file_digest(stream, "sha256").hexdigest()
        asset = assets[path.name]
        if asset["state"] != "uploaded" or asset.get("digest") != digest:
            sys.exit(f"{path.name}: expected uploaded asset with {digest}, "
                     f"found state={asset['state']} digest={asset.get('digest')}")
    if missing:
        if release.get("immutable"):
            sys.exit(f"Immutable release {tag} is missing: {', '.join(p.name for p in missing)}")
        subprocess.run(["gh", "release", "upload", tag, *missing, "--repo", repo], check=True)
