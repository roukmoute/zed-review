# Zed Review guide

## Storage and updates

Each review has its own checkout of a committed revision. Git access is used to fetch objects into an isolated repository. The original checkout, current branch and uncommitted changes stay untouched. Git LFS objects and submodules are not downloaded automatically. A new pair of commits gets its own entry. Reopen a previous snapshot from the library or with `zed-review --open ID`.

- The default library is `~/.local/share/zed-review/data/reviews`. Review metadata and comments live beside each checkout. Back up the entire data directory, including `zed.json`. Anyone with access to this directory can read the code and drafts.
- The editor profile is `~/.local/share/zed-review/profile`. Install language support in this profile. If you manually configure a language server list, include `zed-review` alongside the server for the language.
- The application is installed in `~/.local/share/zed-review/zed-review.app`. The base directory follows `XDG_DATA_HOME`. Reinstalling updates the binaries and keeps the existing profile and reviews.
- For an isolated installation, set absolute paths in `ZED_REVIEW_DATA` and `ZED_REVIEW_PROFILE`. Use a separate profile for each library.
- To remove the application, close it and delete only the app directory, `~/.local/bin/zed-review` and the desktop entry `io.github.roukmoute.ZedReview.desktop` in your local applications directory. Remove the profile or library separately if you no longer need them.

## Import drafts

Run `zed-review --import FILE.json` with a trusted export. This example creates a valid input using your current Git repository and its last two commits. Choose a repository with at least two commits.

```sh
python3 - <<'PY'
import json
from pathlib import Path
from subprocess import check_output

def git(*args):
    return check_output(["git", *args], text=True).strip()

packet = {
    "version": 1,
    "repository": git("rev-parse", "--show-toplevel"),
    "base": git("rev-parse", "HEAD^"),
    "head": git("rev-parse", "HEAD"),
    "comments": [{"title": "Coverage", "body": "What happens if the list is empty?"}],
}
with Path("review.json").open("x") as stream:
    json.dump(packet, stream)
PY
zed-review --import review.json
```

Provide an absolute path and full Git object IDs. A comment requires a nonempty `body` and accepts a `title`. Use one of the following destinations.

| Additional fields | Destination |
| --- | --- |
| None | General discussion |
| `"path": "src/main.rs", "start": 4, "end": 7` | Tracked source file, inclusive one-based lines in the head revision |
| `"discussion": "1234abcd1234abcd1234abcd1234abcd1234abcd"` | Reply to an existing GitLab thread |

The optional top-level `gitlab_url` is the canonical HTTPS URL of the matching merge request. Omitting it keeps the review local. Use `warning` for text the reviewer needs to see. Review files are limited to 16 MiB. The import merges new drafts and preserves local edits and publication receipts. Within a review the same original text at the same target is imported once. The import never publishes anything. Check the destination and selected drafts before sending. Use the first line's code actions for general comments and replies.

## Build from source

Check out the `review` branch on Linux x86_64. Install rustup, Python 3, Git, Clang, binutils, jq and the [Zed Linux dependencies](https://zed.dev/docs/development/linux). The upstream `script/linux` installs system packages. The editor uses the pinned Rust toolchain from the repository root.

```sh
./review/build
./target/zed-review/install
~/.local/bin/zed-review --help
```

The editor and CLI are built separately. For a distributable build, generate dependency notices with `./script/generate-licenses` before building. The workflow runs tests, packages both executables and the installer, and publishes Linux archives and SHA256 checksums for `review-v*` tags.

## Development

The standalone Cargo workspace in `review-core` owns the library, import, editor dialogs and publication. Source adapters in `source.rs` prepare Git snapshots. Only sessions with a verified GitLab target expose publishing actions. The Zed integration renders diagnostics as native cards and routes gutter gestures to the embedded review server.

```sh
cargo test --locked --manifest-path review-core/Cargo.toml
cargo build --locked --manifest-path review-core/Cargo.toml
python3 review/tests/sources.py review-core/target/debug/review-cli
python3 review/tests/smoke.py review-core/target/debug/review-cli
```

The Python tests also accept the compiled `target/debug/zed` instead of the standalone harness. They use local Git repositories and simulated clients.
