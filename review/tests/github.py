"""Publish and edit a GitHub comment through Zed's language server, entirely offline."""

import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from smoke import server, set_pending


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
if method == "GET":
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


def exercise(binary, home):
    tools = home / "bin"
    tools.mkdir()
    (tools / "git").symlink_to(shutil.which("git"))
    (tools / "python3").symlink_to(sys.executable)
    client = tools / "gh"
    client.write_text(CLIENT)
    client.chmod(0o700)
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
    packet = dict(version=1, repository=str(demo / "checkout"), github_url=URL,
                  base=session["base"], head=session["head"], comments=[first, outside])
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
    corrected = "Vérifie aussi le cas où le montant est nul."

    set_pending(binary, folder, env, True)
    set_pending(binary, folder, env, False)
    assert not log.exists()
    with server(binary, folder, env) as (send, read, commands):
        assert "zed-review.submit" in commands
        initial = read()["params"]["diagnostics"]
        draft, other = (entry["data"] for entry in initial)
        assert draft["available"] and not draft["published"]

        def actions(request_id, **context):
            send("textDocument/codeAction", {
                "textDocument": {"uri": (folder / "checkout/invoice.js").as_uri()},
                "range": initial[0]["range"], "context": dict(diagnostics=[], **context),
            }, request_id)
            response = read()
            assert response.get("id") == request_id, response
            return {a["command"]["command"]: a["title"] for a in response["result"]}

        assert "Publier sur GitHub" in actions(10)["zed-review.publish"]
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
                        start_side="RIGHT", start_line=5, body=first["body"])
        assert [json.loads(line) for line in log.read_text().splitlines()] == [
            ["POST", PULL + "/comments", expected]
        ]

        editor = folder / (draft["draftId"] + ".md")
        editor.write_text(corrected + "\n")
        document = {"uri": editor.as_uri()}
        send("textDocument/didOpen", {"textDocument": dict(document, text=editor.read_text())})
        send("textDocument/didSave", {"textDocument": document})
        edited = read()["params"]["diagnostics"][0]["data"]
        assert edited["published"] and edited["modified"]
        assert "Mettre à jour sur GitHub" in actions(12)["zed-review.update"]
        assert len(log.read_text().splitlines()) == 1
        updated = execute(6, "update", edited)[0]["data"]
        assert updated == published

    assert [json.loads(line) for line in log.read_text().splitlines()] == [
        ["POST", PULL + "/comments", expected], ["PATCH", COMMENT, {"body": corrected}]
    ]
    assert run("--prepare-only", "--import", payload) == str(folder)
    exported = run("--export", folder.name)
    assert exported.count(corrected) == 1 and first["body"] not in exported
    assert "Publié" in exported and "Brouillon" in exported


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory).resolve())
    print("PASS: GitHub drafts, explicit multiline publication, edits and stale revision checks")
