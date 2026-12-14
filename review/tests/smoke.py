"""Offline editor contract. Never resolve a real GitLab client or access a remote."""
from contextlib import contextmanager
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile


@contextmanager
def server(binary, folder, env):
    proc = subprocess.Popen(
        [binary, "--zed-lsp", folder / "checkout"], env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    )

    def send(method, params=None, request_id=None):
        data = {"jsonrpc": "2.0", "method": method, "params": params}
        if request_id is not None:
            data["id"] = request_id
        body = json.dumps(data).encode()
        proc.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        proc.stdin.flush()

    def read():
        length = None
        while True:
            header = proc.stdout.readline()
            assert header, "Unexpected end of language server output"
            if header == b"\r\n":
                break
            if header.lower().startswith(b"content-length:"):
                length = int(header.split(b":", 1)[1])
        assert length
        message = json.loads(proc.stdout.read(length))
        assert message.get("method") != "window/showMessageRequest", message
        assert "error" not in message, message
        return message

    try:
        signal.alarm(30)
        send("initialize", {"capabilities": {"experimental": {"zedReviewGutter": True,
                                                                "zedReviewBlocks": True}}}, 1)
        capabilities = read()["result"]["capabilities"]
        send("initialized", {})
        assert capabilities["experimental"]["zedReviewGutter"]
        yield send, read, capabilities["executeCommandProvider"]["commands"]
        send("shutdown", None, 100)
        while read().get("id") != 100:
            pass
        send("exit")
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0
    finally:
        signal.alarm(0)
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def set_pending(binary, folder, env, include):
    with server(binary, folder, env) as (send, read, commands):
        toggle = "zed-review.togglePending"
        assert toggle in commands
        diagnostic = read()["params"]["diagnostics"][0]
        card = diagnostic["data"]
        assert card["inReview"] == (not include)
        assert card["available"] == include
        keys = [card["runId"], card["draftId"]]
        send("textDocument/codeAction", {
            "textDocument": {"uri": (folder / "checkout/invoice.js").as_uri()},
            "range": diagnostic["range"], "context": {"diagnostics": []}}, 2)
        actions = {a["command"]["command"]: a["command"] for a in read()["result"]}
        assert actions[toggle]["arguments"] == [*keys, include]
        assert ("zed-review.publish" in actions) == include
        assert "zed-review.submit" in actions

        if not include:
            # A stale card from before inclusion must not bypass the review.
            send("workspace/executeCommand", {
                "command": "zed-review.publish", "arguments": [*keys, False]}, 3)
            acknowledged = rejected = False
            while not (acknowledged and rejected):
                message = read()
                if message.get("id") == 3:
                    acknowledged = True
                if message.get("method") == "window/showMessage":
                    assert message["params"]["type"] == 1, message
                    rejected = True

        send("workspace/executeCommand", actions[toggle], 4)
        while True:
            message = read()
            if message.get("method") == "textDocument/publishDiagnostics":
                updated = message["params"]["diagnostics"][0]["data"]
                assert updated["inReview"] == include
                assert updated["available"] == (not include)
                assert updated["editable"] and not updated["published"]
                break
            if message.get("method") == "window/showMessage":
                assert message["params"]["type"] != 1, message
        state = json.loads((folder / "zed.json").read_text())
        assert state.get("pending", []) == ([card["draftId"]] if include else [])
        assert not state["receipts"]


def exercise(binary, home):
    tools = home / "bin"
    tools.mkdir()
    (tools / "git").symlink_to(shutil.which("git"))
    (tools / "python3").symlink_to(sys.executable)
    client = tools / "glab"
    client.write_text('''#!/usr/bin/env python3
from pathlib import Path
import json
import sys

home = Path.home()
args = sys.argv[1:]
assert args[:3] == ["api", "--hostname", "gitlab.example"]
endpoint = "projects/team%2Fproject/merge_requests/12"
if args[-1] == endpoint:
    print((home / "metadata").read_text())
elif args[-1] == endpoint + "/diffs?per_page=100":
    print(json.dumps([{"old_path": "invoice.js", "new_path": "invoice.js",
                       "diff": "@@ -3,1 +3,5 @@\\n }\\n+\\n+checkout\\n+amount\\n+return"}]))
else:
    assert args[-1] == endpoint + "/discussions" and "POST" in args
    with (home / "sent").open("a") as out:
        print(json.dumps(json.load(sys.stdin)), file=out)
    print(json.dumps({"id": "abc123", "notes": [{"id": 42}]}))
''')
    client.chmod(0o700)
    env = dict(HOME=str(home), PATH=str(tools), GIT_CONFIG_NOSYSTEM="1",
               GIT_ALLOW_PROTOCOL="file", ZED_REVIEW_DATA=str(home / "data"), LANG="C.UTF-8")

    def run(*args, success=True):
        result = subprocess.run([binary, "--review", *args], env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=30)
        assert (result.returncode == 0) == success, (args, result.stderr)
        return result.stdout.strip()

    folder = Path(run("--prepare-only", "--demo"))
    assert folder.name in run("--list")
    assert "Montant de la facture" in run("--export", folder.name)
    assert run("--prepare-only", "--open", folder.name) == str(folder)
    run("--prepare-only", "--open", "../checkout", success=False)
    with server(binary, folder, env) as (send, read, commands):
        assert "zed-review.add" in commands and "zed-review.submit" not in commands
        assert "zed-review.togglePending" not in commands
        card = read()["params"]["diagnostics"][0]
        assert card["range"]["start"]["line"] == 5
        assert card["data"]["editable"] and not card["data"]["available"]
        send("textDocument/codeAction", {
            "textDocument": {"uri": (folder / "checkout/invoice.js").as_uri()},
            "range": {"start": {"line": 4, "character": 0}, "end": {"line": 7, "character": 0}},
            "context": {"diagnostics": []}}, 2)
        actions = read()["result"]
        add = next(a["command"] for a in actions if a["command"]["command"] == "zed-review.add")
        assert add["arguments"][-2:] == [5, 7]
        assert not any(a["command"]["command"] == "zed-review.publish" for a in actions)

    session = json.loads((folder / "review.json").read_text())
    url = "https://gitlab.example/team/project/-/merge_requests/12"
    packet = dict(version=1, repository=str(folder / "checkout"), gitlab_url=url,
                  base=session["base"], head=session["head"],
                  comments=[dict(title="Remise", body="Vérifie le montant.", path="invoice.js",
                                 start=5, end=6), dict(body="Merci !"), dict(body="Oui.", discussion="a" * 40)])
    (home / "metadata").write_text(json.dumps(dict(iid=12, web_url=url, state="opened",
        diff_refs=dict(base_sha=session["base"], head_sha=session["head"], start_sha=session["base"]))))
    payload = home / "input.json"
    payload.write_text(json.dumps(packet))
    imported = Path(run("--prepare-only", "--import", payload))
    assert imported != folder and not (home / "sent").exists()
    assert run("--prepare-only", "--import", payload) == str(imported)
    assert run("--export", imported.name).count("Vérifie le montant.") == 1
    original = (imported / "zed.json").read_bytes()
    packet["comments"].append(dict(body="bad path", path="../review.json", start=1, end=1))
    payload.write_text(json.dumps(packet))
    run("--prepare-only", "--import", payload, success=False)
    assert original == (imported / "zed.json").read_bytes()
    set_pending(binary, imported, env, True)
    packet["comments"][-1] = dict(body="Autre commentaire.")
    payload.write_text(json.dumps(packet))
    assert run("--prepare-only", "--import", payload) == str(imported)
    set_pending(binary, imported, env, False)
    with server(binary, imported, env) as (send, read, commands):
        assert "zed-review.submit" in commands
        data = read()["params"]["diagnostics"][0]["data"]
        assert data["available"] and not data["published"]
        assert not (home / "sent").exists()
        send("workspace/executeCommand", {"command": "zed-review.publish",
             "arguments": [data["runId"], data["draftId"], False]}, 3)
        seen = False
        for _ in range(6):
            message = read()
            if message.get("method") == "textDocument/publishDiagnostics":
                updated = message["params"]["diagnostics"][0]["data"]
                seen = updated["published"] and updated["editable"] and not updated["available"]
            if message.get("method") == "window/showMessage":
                assert message["params"]["type"] == 3, message
                break
        assert seen
    writes = (home / "sent").read_text().splitlines()
    assert len(writes) == 1 and json.loads(writes[0])["body"] == "Vérifie le montant."
    assert "Publié" in run("--export", imported.name)
    print("PASS: independent local review, import, Markdown export, pending review and explicit publication")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(), Path(directory).resolve())
