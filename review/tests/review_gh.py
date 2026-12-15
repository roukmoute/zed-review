#!/usr/bin/python3
"""Offline gh fixture for GitHub batch tests."""

import json
from pathlib import Path
import sys

home = Path.home()
args = sys.argv[1:]
assert args[:3] == ["api", "--hostname", "github.com"]
method = args[args.index("--method") + 1] if "--method" in args else "GET"
endpoint = args[-1].removeprefix("repos/acme/demo/")
pull = "https://api.github.com/repos/acme/demo/pulls/42"
actor = {"id": 7}

if endpoint == "graphql":
    from github_graphql import respond
    respond(home, actor["id"])
    sys.exit()

if method == "GET":
    if endpoint == "user":
        print(json.dumps(actor))
    elif endpoint in ("pulls/41", "pulls/42"):
        print((home / "pr.json").read_text())
    elif endpoint in ("pulls/41/files?per_page=100&page=1", "pulls/42/files?per_page=100&page=1"):
        print(json.dumps([{"filename": "invoice.js", "patch": "@@ -3 +3,5 @@\n }\n+\n+checkout\n+amount\n+return"}]))
    else:
        assert endpoint in ("pulls/42/reviews/72", "pulls/42/reviews/99")
        print((home / "review.json").read_text())
    sys.exit()

body = json.load(sys.stdin)
with (home / "log").open("a") as log:
    print(json.dumps([method, endpoint, body]), file=log)
if (home / "reject").exists() or (
    endpoint == "pulls/42/reviews" and (home / "reject-review").exists()
):
    print('HTTP/2.0 422 Unprocessable Entity\n\n{}')
    sys.exit(1)
if (home / "lost").exists():
    sys.exit(1)
if endpoint == "issues/42/comments":
    note = dict(body, id=71, user=actor, issue_url="https://api.github.com/repos/acme/demo/issues/42")
elif endpoint == "pulls/42/reviews/99/events":
    pending = home / "pending.json"
    review = json.loads(pending.read_text())
    assert method == "POST" and review["state"] == "PENDING"
    if review["body"]:
        assert body["body"] == review["body"] or body["body"].startswith(review["body"] + "\n\n---\n\n")
    assert set(body) <= {"body", "event"}
    state = {"APPROVE": "APPROVED", "COMMENT": "COMMENTED", "REQUEST_CHANGES": "CHANGES_REQUESTED"}
    note = dict(body, user=actor, id=99, state=state[body["event"]], pull_request_url=pull,
                commit_id=review["commit"]["oid"])
    (home / "review.json").write_text(json.dumps(note))
    pending.unlink()
elif method == "PUT":
    assert endpoint in ("pulls/42/reviews/72", "pulls/42/reviews/99")
    note = dict(json.loads((home / "review.json").read_text()), **body)
    (home / "review.json").write_text(json.dumps(note))
else:
    assert endpoint == "pulls/42/reviews" and method == "POST"
    state = {"APPROVE": "APPROVED", "COMMENT": "COMMENTED", "REQUEST_CHANGES": "CHANGES_REQUESTED"}
    note = dict(body, user=actor, id=70 + len((home / "log").read_text().splitlines()),
                state=state[body["event"]], pull_request_url=pull)
    (home / "review.json").write_text(json.dumps(note))
print("HTTP/2.0 200 OK\n\n" + json.dumps(note))
