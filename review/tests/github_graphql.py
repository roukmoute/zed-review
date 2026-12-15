"""Pending reviews for the offline gh clients used by the editor and batch tests."""

import json
import re
import sys


def respond(home, actor_id):
    request = json.load(sys.stdin)
    query = request["query"]
    variables = request["variables"]
    metadata = json.loads((home / "pr.json").read_text())
    store = home / "pending.json"
    review = json.loads(store.read_text()) if store.exists() else None
    head = metadata["head"]["sha"]
    if "query PendingReview" in query:
        owner, name = metadata["html_url"].split("/")[3:5]
        cursor = variables.pop("cursor")
        assert variables == dict(owner=owner, name=name, number=metadata["number"])
        nodes = []
        if review and review["state"] == "PENDING":
            comments = review["comments"]
            # One comment per page forces discovery of linked drafts beyond the first page.
            start = 0 if cursor is None else [c["id"] for c in comments].index(cursor) + 1
            items = comments[start:start + 1]
            page = dict(hasNextPage=start + 1 < len(comments), endCursor=items[0]["id"] if items else None)
            nodes.append(dict(review, comments=dict(totalCount=len(comments), pageInfo=page,
                                                    nodes=items)))
        pull = dict(id="PR", number=metadata["number"], url=metadata["html_url"],
                    state=metadata["state"].upper(), baseRefOid=metadata["base"]["sha"],
                    headRefOid=head, reviews=dict(totalCount=len(nodes), nodes=nodes))
        data = dict(viewer=dict(databaseId=actor_id), repository=dict(pullRequest=pull))
    else:
        operation = re.search(r"\{\s*(\w+)\s*\(", query).group(1)
        fields = variables["input"]
        with (home / "mutations").open("a") as log:
            print(json.dumps([operation, fields]), file=log)
        if operation == "addPullRequestReview":
            assert not review or review["state"] != "PENDING"
            assert fields == dict(pullRequestId="PR", commitOID=head)
            review = dict(id="PRR", fullDatabaseId="99", state="PENDING", viewerDidAuthor=True,
                          body="", commit=dict(oid=head), comments=[])
            result = dict(pullRequestReview=review)
        else:
            assert review and review["state"] == "PENDING"
            comments = review["comments"]
            parent = dict(id=review["id"], state=review["state"])
            if operation == "updatePullRequestReview":
                assert fields["pullRequestReviewId"] == review["id"]
                review["body"] = fields["body"]
                result = dict(pullRequestReview=review)
            elif operation == "addPullRequestReviewThread":
                assert fields["pullRequestReviewId"] == review["id"]
                number = max((int(c["fullDatabaseId"]) for c in comments), default=4_499_999_999) + 1
                note = dict(id=f"PRC{number}", fullDatabaseId=str(number), state="PENDING",
                            viewerDidAuthor=True, path=fields["path"], line=fields["line"],
                            startLine=fields.get("startLine"), body=fields["body"],
                            replyTo=None, outdated=False)
                comments.append(note)
                result = dict(thread=dict(comments=dict(nodes=[dict(note, pullRequestReview=parent)])))
            elif operation == "updatePullRequestReviewComment":
                note = next(c for c in comments if c["id"] == fields["pullRequestReviewCommentId"])
                note["body"] = fields["body"]
                result = dict(pullRequestReviewComment=dict(note, pullRequestReview=parent))
            else:
                assert operation == "deletePullRequestReviewComment"
                note = next(c for c in comments if c["id"] == fields["id"])
                comments.remove(note)
                result = dict(pullRequestReview=review, pullRequestReviewComment=dict(id=note["id"]))
        store.write_text(json.dumps(review))
        lost = home / f"lose-{operation}-response"
        if lost.exists():
            lost.unlink()
            sys.exit(1)
        data = {operation: result}
    print("HTTP/2.0 200 OK\r\n\r\n" + json.dumps(dict(data=data)))
