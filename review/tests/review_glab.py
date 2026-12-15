#!/usr/bin/python3
"""Stateful GitLab fixture for the isolated private-draft batch test."""
import json
from pathlib import Path
import sys

home = Path.home()

args = sys.argv[1:]
assert args[:3] == ["api", "--hostname", "gitlab.example"]
endpoint = "projects/team%2Fproject/merge_requests/12"
resource = args[-1].removeprefix(endpoint).split("?")[0]
method = args[args.index("--method") + 1] if "--method" in args else "GET"
store = home / "remote.json"
remote = json.loads(store.read_text())
drafts = remote["drafts"]
threads = remote["threads"]
if method == "GET":
    if resource == "user":
        result = {"id": 8}
    elif not resource:
        result = remote["mr"]
    elif resource == "/draft_notes":
        result = list(drafts.values())
    elif resource == "/discussions":
        result = threads
    else:
        assert resource.startswith("/draft_notes/")
        result = drafts[resource.split("/")[-1]]
    print(json.dumps(result))
    sys.exit()

assert "--include" in args
payload = json.load(sys.stdin)
with (home / "log").open("a") as out:
    print(method, resource, file=out)
if (home / "reject").exists():
    print("HTTP/1.1 403 Forbidden\r\n\r\n{}")
    sys.exit(1)
if method == "POST" and resource == "/draft_notes":
    assert set(payload) == {"note"}
    key = str(remote["next"])
    remote["next"] += 1
    result = drafts[key] = dict(id=int(key), note=payload["note"], author_id=8,
                                discussion_id=None, merge_request_id=60, resolve_discussion=False)
elif method == "PUT" and resource.endswith("/publish"):
    _, route, key, action = resource.split("/")
    assert route == "draft_notes" and action == "publish"
    note = drafts.pop(key)
    threads.append(dict(id=f"{int(key):040x}", notes=[
        dict(id=100 + int(key), body=note["note"], author={"id": 8}, system=False)
    ]))
    result = None
elif method == "PUT" and resource.startswith("/draft_notes/"):
    result = drafts[resource.split("/")[-1]]
    result["note"] = payload["note"]
else:
    raise AssertionError((method, resource))

store.write_text(json.dumps(remote))
if (home / "lost-response").exists():
    sys.exit(1)
if result:
    print("HTTP/1.1 200 OK\r\n\r\n" + json.dumps(result))
else:
    print("HTTP/1.1 204 No Content\r\n\r\n", end="")
