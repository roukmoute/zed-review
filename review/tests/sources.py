"""Offline smoke tests for the three source adapters. Pass the built editor or review-cli."""

import json
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile

from smoke import server


GITLAB = "https://gitlab.example/team/group/project/-/merge_requests/12"
GITHUB = "https://github.com/team/project/pull/42"

# Besides returning the fake API responses, reject *any* other operation,
# including writes, unexpected hosts or repository-local CLI configuration.
CLIENT = """#!/usr/bin/env python3
import os
from pathlib import Path
import sys

home = Path.home()
client = Path(sys.argv[0]).name
with (home / 'calls').open('a') as log:
    print(client, *sys.argv[1:], file=log)
if sys.argv[1:] == ['auth', 'git-credential', 'get']:
    host = 'gitlab.example' if client == 'glab' else 'github.com'
    assert 'host=' + host in sys.stdin.read().splitlines()
    if client == 'glab':
        assert os.environ['GITLAB_HOST'] == host and 'GITLAB_TOKEN' not in os.environ
    print('username=test')
    print('password=fixture-only')
    sys.exit(0)
expected = {
    'glab': ['api', '--hostname', 'gitlab.example', 'projects/team%2Fgroup%2Fproject/merge_requests/12'],
    'gh': ['api', '--hostname', 'github.com', 'repos/team/project/pulls/42'],
}
assert sys.argv[1:] == expected[client] and Path.cwd() == Path('/')
print((home / (client + '.json')).read_text())
"""

# Exercise the real credential protocol without allowing network transports.
PRIVATE_GIT = r"""#!/usr/bin/env python3
import os
from pathlib import Path
import subprocess
import sys

home = Path.home()
git = str(home / 'bin' / 'real' / 'git')
args = sys.argv[1:]
if 'fetch' in args:
    index = args.index('--') + 1
    remote = args[index]
    with (home / 'attempts').open('a') as log:
        if remote.startswith('https://'):
            if 'credential.helper=' not in args:
                print('default', file=log)
                sys.exit(1)
            print('account', file=log)
            assert 'http.followRedirects=false' in args
            command = [git, *args[:args.index('fetch')], 'credential', 'fill']
            for url in ['https://unrelated.example/project', remote]:
                result = subprocess.run(command, input='url=' + url + '\n\n',
                                        text=True, capture_output=True)
                assert (result.returncode == 0) == (url == remote)
                assert ('password=fixture-only' in result.stdout) == (url == remote)
            if os.environ['ACCESS_TEST'] != 'account':
                sys.exit(1)
        else:
            assert remote.startswith('ssh://git@')
            socket = home / '.bitwarden-ssh-agent.sock'
            if os.getenv('SSH_AUTH_SOCK') != str(socket):
                print('ssh', file=log)
                if os.environ['ACCESS_TEST'] == 'host-key':
                    print('Host key verification failed. fixture-only', file=sys.stderr)
                    sys.exit(1)
                error = ('Too many authentication failures' if os.environ['ACCESS_TEST'] == 'bitwarden'
                         else 'Permission denied (publickey).')
                print(error, 'fixture-only', file=sys.stderr)
                sys.exit(1)
            print('bitwarden', file=log)
            args[index] = (home / 'source repo').as_uri()
os.execv(git, [git, *args])
"""


def exercise(editor, home):
    tools = home / "bin"
    tools.mkdir()
    (tools / "git").symlink_to(shutil.which("git"))
    (tools / "python3").symlink_to(sys.executable)
    for name in ("gh", "glab"):
        client = tools / name
        client.write_text(CLIENT)
        client.chmod(0o700)

    env = {
        "HOME": str(home),
        "ZED_REVIEW_DATA": str(home / "data"),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_ALLOW_PROTOCOL": "file",
        "GIT_TERMINAL_PROMPT": "0",
        "PATH": str(tools),
        "LANG": "C.UTF-8",
    }
    source = home / "source repo"
    source.mkdir()

    def run(*command, success=True):
        result = subprocess.run(
            command, cwd=source, env=env, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=30,
        )
        assert (result.returncode == 0) == success, (command, result.stderr, result.stdout)
        return result.stdout.strip()

    def prepare(address, *options, success=True):
        output = run(editor, "--review", "--prepare-only", address, *options, success=success)
        if not success:
            return
        folder = Path(output)
        assert folder.parent == Path(env["ZED_REVIEW_DATA"]) / "reviews", output
        info = json.loads((folder / "review.json").read_text())
        checkout = folder / "checkout"
        assert run("git", "-C", checkout, "rev-parse", "HEAD") == info["head"]
        assert run("git", "-C", checkout, "rev-parse", "--verify", info["base"] + "^{commit}") == info["base"]
        assert run("git", "-C", checkout, "remote") == ""
        assert not (checkout / ".git" / "FETCH_HEAD").exists()
        assert (checkout / "client.js").read_text() == "ready"
        assert (folder / "zed.json").is_file()
        return folder, info

    run("git", "init", "-q", "--initial-branch=main")
    run("git", "config", "user.name", "Reviewer")
    run("git", "config", "user.email", "reviewer@example.test")
    code = source / "client.js"
    code.write_text("before")
    run("git", "add", "client.js")
    run("git", "commit", "-m", "base")
    base = run("git", "rev-parse", "HEAD")
    run("git", "checkout", "-b", "feature")
    code.write_text("ready")
    run("git", "commit", "-am", "under review")
    head = run("git", "rev-parse", "HEAD")
    run("git", "update-ref", "refs/merge-requests/12/head", head)
    run("git", "update-ref", "refs/pull/42/head", head)
    run("git", "checkout", "main")
    run("git", "commit", "--allow-empty", "-m", "advanced target branch")
    target = run("git", "rev-parse", "HEAD")
    run("git", "checkout", "--detach", head)
    code.write_text("uncommitted")

    local, info = prepare(source)
    assert info["source"] == str(source) and not info.get("gitlab_url")
    assert (info["base"], info["head"]) == (base, head)
    assert prepare(source, "--base", "HEAD~1", "--head", "feature")[0] == local
    assert prepare(source, "--base", "main", "--head", "feature")[0] != local
    shallow = home / "shallow"
    run("git", "clone", "--depth=1", "--branch=feature", source.as_uri(), shallow)
    assert prepare(shallow)[1]["base"] == head
    prepare(source, "--head", "unknown", success=False)
    prepare(GITHUB, "--base", "main", success=False)
    prepare("https://name:secret@gitlab.example/team/group/project/-/merge_requests/12", success=False)
    calls = home / "calls"
    assert not calls.exists()

    for remote in ["https://gitlab.example/team/group/project.git", "https://github.com/team/project.git"]:
        run("git", "config", "--global", "--add", f"url.{source.as_uri()}.insteadOf", remote)
    gitlab = dict(web_url=GITLAB, iid=12, state="opened", sha=head,
                  diff_refs=dict(head_sha=head, base_sha=base, start_sha=target))
    github = dict(html_url=GITHUB, number=42, state="open", head=dict(sha=head), base=dict(sha=target))
    (home / "glab.json").write_text(json.dumps(gitlab))
    (home / "gh.json").write_text(json.dumps(github))

    merge_request, info = prepare(GITLAB + "#note_123")
    assert info["source"] == info["gitlab_url"] == GITLAB
    assert (info["base"], info["head"]) == (base, head)
    pull_request, info = prepare(GITHUB)
    assert info["source"] == GITHUB and not info.get("gitlab_url")
    assert (info["base"], info["head"]) == (target, head)
    assert len({local, merge_request, pull_request}) == 3

    publishing = {"zed-review.publish", "zed-review.update", "zed-review.submit",
                  "zed-review.togglePending"}
    for folder in (local, merge_request, pull_request):
        with server(editor, folder, env) as (_, _, commands):
            if folder == local:
                assert publishing.isdisjoint(commands)
            else:
                assert publishing.issubset(commands)

    library = local.parent
    before = set(library.iterdir())
    (home / "gh.json").write_text(json.dumps(dict(github, number=99)))
    prepare(GITHUB, success=False)
    (home / "glab.json").write_text(json.dumps(dict(gitlab, state="unknown")))
    prepare(GITLAB, success=False)
    # A force push between the API read and the fetch must not create a review.
    moved = dict(gitlab, sha=target, diff_refs=dict(head_sha=target, base_sha=base))
    (home / "glab.json").write_text(json.dumps(moved))
    prepare(GITLAB, success=False)
    assert set(library.iterdir()) == before
    assert code.read_text() == "uncommitted"
    assert [line.split()[0] for line in calls.read_text().splitlines()] == ["glab", "gh", "gh", "glab", "glab"]

    for folder, address, provider, client, metadata, revision in [
        (merge_request, GITLAB, "gitlab_url", "glab", gitlab, base),
        (pull_request, GITHUB, "github_url", "gh", github, target),
    ]:
        packet = dict(version=1, repository=str(source), base=revision, head=head,
                      comments=[dict(title="Note", body="Keep this draft",
                                     path="client.js", start=1, end=1)])
        packet[provider] = address
        path = home / "draft.json"
        path.write_text(json.dumps(packet))
        assert prepare("--import", path)[0] == folder
        drafts = (folder / "zed.json").read_bytes()
        calls.write_text("")
        response = home / (client + ".json")
        response.write_text(json.dumps(dict(metadata, state="closed")))
        archived, info = prepare(address)
        assert archived == folder and info["archived"]
        assert (archived / "zed.json").read_bytes() == drafts
        assert prepare("--import", path)[1]["archived"]
        assert "Keep this draft" in run(editor, "--review", "--export", folder.name)
        with server(editor, folder, env) as (send, read, commands):
            assert publishing.isdisjoint(commands) and "zed-review.add" in commands
            card = read()["params"]["diagnostics"][0]["data"]
            assert card["editable"] and not card["available"] and card["provider"] is None
            send("workspace/executeCommand", {
                "command": "zed-review.publish",
                "arguments": [card["runId"], card["draftId"], False]}, 2)
            refusal = read()
            assert refusal["method"] == "window/showMessage" and refusal["params"]["type"] == 1
            assert read().get("id") == 2

        response.write_text(json.dumps(metadata))
        reopened, info = prepare(address)
        assert reopened == folder and not info.get("archived")
        assert (reopened / "zed.json").read_bytes() == drafts
        with server(editor, folder, env) as (_, _, commands):
            assert publishing.issubset(commands)
        assert [line.split()[0] for line in calls.read_text().splitlines()] == [client, client]

    # A merged request can outlive its temporary merge-request ref.
    run("git", "update-ref", "-d", "refs/merge-requests/12/head")
    (home / "glab.json").write_text(json.dumps(dict(
        gitlab, state="merged", diff_refs=dict(head_sha=head, base_sha=target))))
    archived, info = prepare(GITLAB)
    assert archived != merge_request and info["archived"]
    with server(editor, archived, env) as (_, _, commands):
        assert publishing.isdisjoint(commands)

    run("git", "update-ref", "refs/merge-requests/12/head", head)
    (home / "glab.json").write_text(json.dumps(gitlab))
    (tools / "real").mkdir()
    (tools / "git").rename(tools / "real/git")
    (tools / "git").write_text(PRIVATE_GIT)
    (tools / "git").chmod(0o700)
    env.update(GITLAB_TOKEN="unrelated", SSH_AUTH_SOCK=str(home / "stale-agent"))
    attempts = home / "attempts"
    for mode, address in [("account", GITLAB), ("account", GITHUB), ("bitwarden", GITLAB)]:
        env.update(ACCESS_TEST=mode, ZED_REVIEW_DATA=str(home / (mode + "-data")))
        attempts.write_text("")
        with socket.socket(socket.AF_UNIX) as agent:
            if mode == "bitwarden":
                agent.bind(str(home / ".bitwarden-ssh-agent.sock"))
            folder, _ = prepare(address)
        expected = ["default", "account"]
        if mode == "bitwarden":
            expected += ["ssh", "bitwarden"]
        assert attempts.read_text().splitlines() == expected
        config = (folder / "checkout/.git/config").read_text()
        assert "credential" not in config and "fixture-only" not in config

    for mode, message in [("host-key", "clé du serveur SSH"), ("denied", "refusé la clé SSH")]:
        if mode == "denied":
            (home / ".bitwarden-ssh-agent.sock").unlink()
        env.update(ACCESS_TEST=mode, ZED_REVIEW_DATA=str(home / (mode + "-data")))
        attempts.write_text("")
        result = subprocess.run(
            [editor, "--review", "--prepare-only", GITLAB], env=env, cwd=source,
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
        )
        assert result.returncode != 0 and message in result.stderr, result.stderr
        assert "fixture-only" not in result.stderr + result.stdout
        assert attempts.read_text().splitlines() == ["default", "account", "ssh"]
        assert not any((Path(env["ZED_REVIEW_DATA"]) / "reviews").iterdir())


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory).resolve())
    print("PASS: local Git, GitLab and GitHub, closed and reopened reviews, stale refs, private repositories and SSH agents")
