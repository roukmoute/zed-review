"""Publish and edit a GitHub comment through Zed's language server, entirely offline."""

import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from smoke import edit_private, execute_toggle, save_markdown, server, set_pending


URL = "https://github.com/team/project/pull/42"
PULL = "repos/team/project/pulls/42"
COMMENT = "repos/team/project/pulls/comments/175"
CLIENT = r'''#!/usr/bin/env python3
import json
from pathlib import Path
import sys

home = Path.home()
args = sys.argv[1:]
assert args[:3] == ["api", "--hostname", "github.com"] and Path.cwd() == Path("/")
method = args[args.index("--method") + 1] if "--method" in args else "GET"
endpoint = args[-1]
pull = "repos/team/project/pulls/42"
comment = "repos/team/project/pulls/comments/175"
store = home / "comment.json"
if endpoint == "graphql":
    from github_graphql import respond
    assert method == "POST" and "--include" in args
    respond(home, 9)
elif method == "GET":
    if endpoint == "user":
        print('{"id": 9}')
    elif endpoint == pull:
        print((home / "pr.json").read_text())
    elif endpoint == pull + "/files?per_page=100&page=1":
        patch = "@@ -3,1 +3,6 @@\n }\n+\n+checkout\n+amount\n+return\n+}"
        print(json.dumps([{"filename": "invoice.js", "patch": patch}]))
    else:
        assert endpoint == comment
        print(store.read_text())
else:
    data = json.load(sys.stdin)
    if (home / "reject").exists():
        assert method == "POST" and endpoint == pull + "/comments"
        (home / "reject").unlink()
        print('HTTP/2.0 422 Unprocessable Entity\r\n\r\n{"message":"Validation failed"}')
        sys.exit(1)
    with (home / "writes").open("a") as log:
        print(json.dumps([method, endpoint, data]), file=log)
    if method == "POST":
        assert endpoint == pull + "/comments"
        note = dict(data, id=175, user={"id": 9}, pull_request_url="https://api.github.com/" + pull)
        status = "201 Created"
    else:
        assert method == "PATCH" and endpoint == comment
        note = dict(json.loads(store.read_text()), **data)
        status = "200 OK"
    store.write_text(json.dumps(note))
    print("HTTP/2.0 " + status + "\r\n\r\n" + store.read_text())
'''


def expect_toggle_error(send, read, command):
    send("workspace/executeCommand", command, 3)
    while True:
        message = read()
        if message.get("method") == "window/showMessage":
            assert message["params"]["type"] == 1, message
            return


def general_drafts(binary, folder, env, home, run, first, second):
    pending = home / "pending.json"
    original = json.loads(pending.read_text())
    assert original["state"] == "PENDING" and not original["body"] and original["comments"]
    state_file = folder / "zed.json"
    inline_id, = json.loads(state_file.read_text())["pending"]
    expected = []

    def check_body(body, *included):
        assert json.loads(pending.read_text()) == dict(original, body=body)
        state = json.loads(state_file.read_text())
        assert set(state["pending"]) == {inline_id, *included} and not state["receipts"]
        assert run("--export", folder.name).count("Brouillon GitHub") == 1 + len(included)
        expected.append(["updatePullRequestReview", dict(pullRequestReviewId=original["id"], body=body)])

    def toggle(comment, include, expect_error=False):
        with server(binary, folder, env) as (send, read, _):
            initial = read()["params"]["diagnostics"]
            # Unanchored comments have actions on line one but no dedicated diagnostic.
            send("textDocument/codeAction", {
                "textDocument": {"uri": (folder / "checkout/invoice.js").as_uri()},
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                "context": {"diagnostics": []}}, 2)
            command, = (a["command"] for a in read()["result"]
                        if a["command"]["command"] == "zed-review.togglePending"
                        and a["title"].endswith(comment["title"]))
            _, draft_id, flag = command["arguments"]
            assert flag == include and "GitHub" in command["title"]
            if expect_error:
                expect_toggle_error(send, read, command)
            else:
                assert execute_toggle(send, read, command, 3) == initial
            return draft_id

    def check_conflict(include):
        previous = pending.read_bytes()
        selected = json.loads(state_file.read_text())["pending"]
        external = dict(original, body="Résumé saisi directement dans GitHub.")
        pending.write_text(json.dumps(external))
        toggle(first, include, expect_error=True)
        assert json.loads(pending.read_text()) == external
        assert json.loads(state_file.read_text())["pending"] == selected
        pending.write_bytes(previous)

    check_conflict(True)
    lost = home / "lose-updatePullRequestReview-response"
    lost.touch()
    toggle(first, True, expect_error=True)
    assert not lost.exists() and json.loads(pending.read_text()) == dict(original, body=first["body"])
    assert json.loads(state_file.read_text())["pending"] == [inline_id]
    writes = (home / "mutations").read_bytes()
    first_id = toggle(first, True)
    assert (home / "mutations").read_bytes() == writes
    check_body(first["body"], first_id)
    second_id = toggle(second, True)
    check_body(first["body"] + "\n\n---\n\n" + second["body"], first_id, second_id)
    assert run("--prepare-only", URL) == str(folder)
    corrected = "Ajoute un test pour `invoice.js`."
    with server(binary, folder, env) as (send, read, _):
        initial = read()["params"]["diagnostics"]
        save_markdown(send, folder, {"draftId": first_id}, corrected)
        # Local save and remote acknowledgement reload the same inline diagnostics.
        for _ in range(2):
            message = read()
            assert message["method"] == "textDocument/publishDiagnostics", message
            assert message["params"]["diagnostics"] == initial
    check_body(corrected + "\n\n---\n\n" + second["body"], first_id, second_id)

    check_conflict(False)
    toggle(first, False)
    check_body(second["body"], second_id)
    toggle(second, False)
    check_body("")
    assert not (home / "writes").exists()
    exported = run("--export", folder.name)
    assert corrected in exported and first["body"] not in exported and second["body"] in exported
    return expected


def recover_draft(binary, folder, env, home):
    lost = home / "lose-addPullRequestReviewThread-response"
    lost.touch()
    with server(binary, folder, env) as (send, read, _):
        card = read()["params"]["diagnostics"][0]["data"]
        expect_toggle_error(send, read, {"command": "zed-review.togglePending",
                            "arguments": [card["runId"], card["draftId"], True]})
    state = json.loads((folder / "zed.json").read_text())
    assert not lost.exists() and card["draftId"] in state["draft_creations"]
    assert not state.get("pending") and not state["receipts"]
    note = json.loads((home / "pending.json").read_text())["comments"][-1]
    writes = (home / "mutations").read_bytes()
    # Retrying after a restart should discover the previous write without repeating it.
    set_pending(binary, folder, env, True)
    state = json.loads((folder / "zed.json").read_text())
    assert not state.get("draft_creations") and (home / "mutations").read_bytes() == writes
    assert state["github_drafts"][card["draftId"]]["id"] == note["id"]
    set_pending(binary, folder, env, False)
    return note["id"]


def exercise(binary, home):
    tools = home / "bin"
    tools.mkdir()
    (tools / "git").symlink_to(shutil.which("git"))
    (tools / "python3").symlink_to(sys.executable)
    client = tools / "gh"
    client.write_text(CLIENT)
    client.chmod(0o700)
    shutil.copyfile(Path(__file__).with_name("github_graphql.py"), tools / "github_graphql.py")
    env = dict(HOME=str(home), PATH=str(tools), GIT_CONFIG_NOSYSTEM="1",
               GIT_ALLOW_PROTOCOL="file", ZED_REVIEW_DATA=str(home / "data"), LANG="C.UTF-8")

    def run(*args, success=True):
        result = subprocess.run([binary, "--review", *args], env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=30)
        assert (result.returncode == 0) == success, (args, result.stderr)
        return result.stdout.strip()

    demo = Path(run("--prepare-only", "--demo"))
    session = json.loads((demo / "review.json").read_text())
    first = dict(body="La remise peut dépasser le total.", path="invoice.js", start=5, end=6)
    outside = dict(body="Cette ligne est hors diff.", path="invoice.js", start=1, end=1)
    general = dict(title="Résumé", body="La facture manque de tests.")
    # A horizontal rule inside one comment must survive editing its neighbour.
    detail = dict(title="Précision", body="Vérifie **aussi** la devise.\n\n---\n\n- EUR\n- USD")
    # Select general before detail, independently of their order in the import.
    packet = dict(version=1, repository=str(demo / "checkout"), github_url=URL,
                  base=session["base"], head=session["head"], comments=[first, outside, detail, general])
    payload = home / "input.json"
    for extra in (dict(gitlab_url="https://gitlab.example/team/project/-/merge_requests/42"),
                  dict(comments=[dict(body="Réponse", discussion="a" * 40)])):
        payload.write_text(json.dumps(dict(packet, **extra)))
        run("--prepare-only", "--import", payload, success=False)
    payload.write_text(json.dumps(packet))
    folder = Path(run("--prepare-only", "--import", payload))
    assert folder != demo
    metadata = dict(html_url=URL, number=42, state="open", user={"id": 7},
                    head={"sha": session["head"]}, base={"sha": session["base"]})
    pr = home / "pr.json"
    pr.write_text(json.dumps(metadata))
    assert run("--prepare-only", URL) == str(folder)
    log = home / "writes"
    mutations = home / "mutations"
    pending = home / "pending.json"
    revised = "La remise doit rester inférieure au total."
    corrected = "Vérifie aussi le cas où le montant est nul."

    assert not log.exists() and not mutations.exists()
    set_pending(binary, folder, env, True)
    review = json.loads(pending.read_text())
    assert review["state"] == "PENDING" and not log.exists()
    note, = review["comments"]
    assert note["body"] == first["body"] and note["state"] == "PENDING"
    body_writes = general_drafts(binary, folder, env, home, run, general, detail)
    # A different comment added in GitHub's UI belongs to the same pending review.
    unrelated = dict(note, id="PRC2", fullDatabaseId="2", body="Autre commentaire privé.")
    review["comments"].insert(0, unrelated)
    pending.write_text(json.dumps(review))
    assert run("--prepare-only", URL) == str(folder)
    edit_private(binary, folder, env, revised)
    assert json.loads(pending.read_text())["comments"] == [unrelated, dict(note, body=revised)]
    set_pending(binary, folder, env, False)
    remaining = dict(review, comments=[unrelated])
    assert json.loads(pending.read_text()) == remaining
    assert not log.exists() and revised in run("--export", folder.name)
    recovered_id = recover_draft(binary, folder, env, home)
    thread = dict(pullRequestReviewId=review["id"], path="invoice.js", line=6, side="RIGHT",
                  startLine=5, startSide="RIGHT")
    private_writes = [
        ["addPullRequestReview", dict(pullRequestId="PR", commitOID=session["head"])],
        ["addPullRequestReviewThread", dict(thread, body=first["body"])],
        *body_writes,
        ["updatePullRequestReviewComment", dict(pullRequestReviewCommentId=note["id"], body=revised)],
        ["deletePullRequestReviewComment", dict(id=note["id"])],
        ["addPullRequestReviewThread", dict(thread, body=revised)],
        ["deletePullRequestReviewComment", dict(id=recovered_id)],
    ]
    assert [json.loads(line) for line in mutations.read_text().splitlines()] == private_writes
    with server(binary, folder, env) as (send, read, commands):
        assert "zed-review.submit" in commands and "zed-review.addGeneral" in commands
        initial = read()["params"]["diagnostics"]
        draft, other = (entry["data"] for entry in initial)
        assert draft["available"] and not draft["published"] and not draft["remoteDraft"]

        def actions(request_id, **context):
            send("textDocument/codeAction", {
                "textDocument": {"uri": (folder / "checkout/invoice.js").as_uri()},
                "range": initial[0]["range"], "context": dict(diagnostics=[], **context),
            }, request_id)
            response = read()
            assert response.get("id") == request_id, response
            return {a["command"]["command"]: a["title"] for a in response["result"]}

        available = actions(10)
        assert "Publier sur GitHub" in available["zed-review.publish"]
        assert "zed-review.addGeneral" in available
        filtered = actions(11, only=["quickfix"])
        assert "zed-review.publish" not in filtered
        assert "zed-review.togglePending" not in filtered

        def execute(request_id, command, card, success=True):
            send("workspace/executeCommand", {"command": "zed-review." + command,
                 "arguments": [card["runId"], card["draftId"], False]}, request_id)
            acknowledged = notified = False
            refreshed = None
            while not (acknowledged and notified):
                message = read()
                if message.get("id") == request_id:
                    acknowledged = True
                if message.get("method") == "textDocument/publishDiagnostics":
                    refreshed = message["params"]["diagnostics"]
                if message.get("method") == "window/showMessage":
                    assert message["params"]["type"] == (3 if success else 1), message
                    notified = True
            return refreshed

        execute(2, "publish", other, success=False)
        pr.write_text(json.dumps(dict(metadata, head={"sha": "a" * 40})))
        execute(3, "publish", draft, success=False)
        pr.write_text(json.dumps(metadata))
        assert not log.exists()

        reject = home / "reject"
        reject.touch()
        execute(7, "publish", draft, success=False)
        assert not reject.exists() and not log.exists()
        assert "zed-review.publish" in actions(13)

        current = execute(4, "publish", draft)
        published, untouched = (entry["data"] for entry in current)
        assert published["published"] and published["editable"] and not published["available"]
        assert untouched == other
        execute(5, "publish", draft, success=False)
        expected = dict(path="invoice.js", commit_id=session["head"], side="RIGHT", line=6,
                        start_side="RIGHT", start_line=5, body=revised)
        assert [json.loads(line) for line in log.read_text().splitlines()] == [
            ["POST", PULL + "/comments", expected]
        ]

        save_markdown(send, folder, draft, corrected)
        edited = read()["params"]["diagnostics"][0]["data"]
        assert edited["published"] and edited["modified"]
        assert "Mettre à jour sur GitHub" in actions(12)["zed-review.update"]
        assert len(log.read_text().splitlines()) == 1
        updated = execute(6, "update", edited)[0]["data"]
        assert updated == published

    assert [json.loads(line) for line in log.read_text().splitlines()] == [
        ["POST", PULL + "/comments", expected], ["PATCH", COMMENT, {"body": corrected}]
    ]
    assert json.loads(pending.read_text()) == remaining
    assert [json.loads(line) for line in mutations.read_text().splitlines()] == private_writes
    assert run("--prepare-only", "--import", payload) == str(folder)
    exported = run("--export", folder.name)
    assert exported.count(corrected) == 1 and first["body"] not in exported
    assert "Publié" in exported and "Brouillon" in exported


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory).resolve())
    print("PASS: private GitHub threads and review body, recovery, multiline publication, edits and stale revisions")
