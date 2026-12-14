#!/usr/bin/python3
"""Offline gh fixture for batch::tests::github_batch."""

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

if method == "GET":
    if endpoint == "user":
        print(json.dumps(actor))
    elif endpoint == "pulls/42":
        print((home / "pr.json").read_text())
    else:
        assert endpoint == "pulls/42/reviews/72"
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
elif method == "PUT":
    assert endpoint == "pulls/42/reviews/72"
    note = dict(json.loads((home / "review.json").read_text()), **body)
else:
    assert endpoint == "pulls/42/reviews" and method == "POST"
    state = {"APPROVE": "APPROVED", "COMMENT": "COMMENTED", "REQUEST_CHANGES": "CHANGES_REQUESTED"}
    note = dict(body, user=actor, id=70 + len((home / "log").read_text().splitlines()),
                state=state[body["event"]], pull_request_url=pull)
    (home / "review.json").write_text(json.dumps(note))
print("HTTP/2.0 200 OK\n\n" + json.dumps(note))
