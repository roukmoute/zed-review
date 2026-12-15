# Zed Review guide

## Storage and updates

Each review has its own checkout of a committed revision. Git access is used to fetch objects into an isolated repository. The original checkout, current branch and uncommitted changes stay untouched. Git LFS objects and submodules are not downloaded automatically. A new pair of commits gets its own entry. Reopen a previous snapshot from the library or with `zed-review --open ID`.

Use the [installation guide](../.github/README.md#get-started) for the download and demo commands. The launcher stores reviews under `data/reviews` and editor settings and extensions under `profile`, relative to the locations below.

| System | Default location |
| --- | --- |
| macOS | `~/Library/Application Support/Zed Review` |
| Windows | `%LOCALAPPDATA%\Zed Review` |
| Linux | `~/.local/share/zed-review` or `$XDG_DATA_HOME/zed-review` |

- Back up the entire `data` directory, including each checkout and its `zed.json`. Anyone with access to the directory can read the code and drafts.
- Install language support in the review profile. If you manually configure a language server list, include `zed-review` alongside the server for the language.
- For an isolated installation, set absolute paths in `ZED_REVIEW_DATA` and `ZED_REVIEW_PROFILE`. Use a separate profile for each library and quit Zed Review before switching profiles.
- To update, quit Zed Review. Replace the app in Applications on macOS or run the new installer on Windows or Linux. All three keep the existing profile and reviews. If you previously used the portable Windows ZIP, you can run the installer and remove the old extracted folder once you have checked your library.
- To uninstall, delete the macOS app or remove **Zed Review** from **Settings → Apps** on Windows. On Linux, delete `zed-review.app` from the default location above, `~/.local/bin/zed-review` and the desktop entry `io.github.roukmoute.ZedReview.desktop` in your local applications directory. Remove the profile or library separately if you no longer need them.

## Find a review

Zed Review opens on **Revues récentes** without contacting GitLab or GitHub. **Rouvrir** reopens the saved revision. To get the latest revision, click **GitLab** or **GitHub** and select a repository and a row. The **Revues** button in the editor opens the browser on the current repository when available. You can also run `zed-review --browse`.

Close the last editor window to return to **Revues récentes** with your saved drafts. On macOS, use the red close button or **⌘⇧W**. Clicking the Dock icon brings a minimized window back. **⌘Q** quits the app. If you prefer to exit when closing the last window, set `"on_last_window_closed": "quit_app"` in the Zed Review profile.

- Sign in with `glab auth login` or `gh auth login`. For a self-managed GitLab server, sign in with `glab auth login --hostname gitlab.example` and paste its HTTPS address in the top field. **Tous les projets** lists accessible merge requests across that server.
- The repository picker hides forks identified by GitLab or GitHub. Reviews sent from a fork to the original repository still appear there. To open a fork itself, paste its URL.
- Paste a repository URL to browse a project outside your membership list. A direct MR or PR link opens the review immediately. From a single project, type a number such as `!123` or `#42` into the search field and press Enter to open it.
- The default list shows open requests by most recent activity. Choose a state, author, reviewer or assignee, label and target branch. Text and filters apply to the loaded rows. Use **Charger la suite** to load another page of 50. On GitLab, **Rechercher** also searches titles and descriptions on the server.
- Closed and merged requests support local notes and export only. Opening a new snapshot requires the server to still provide the associated commits. A previously saved snapshot remains available from **Revues récentes**.

### Reading a private repository

The browser lists projects through the platform API. Opening a review also requires Git access to the code. Zed Review first uses your normal HTTPS configuration. If needed, it retries with the signed-in `glab` or `gh` account for that host, then tries SSH. The retry uses a temporary Git credential helper and leaves your global Git settings unchanged.

On Linux and macOS, if the SSH server rejects the key, Zed Review checks for a different [Bitwarden SSH agent](https://bitwarden.com/help/ssh-agent/) at its standard location. To use it, enable the SSH agent in Bitwarden and unlock your vault. If you have configured a specific `IdentityAgent` or `IdentitiesOnly` in OpenSSH, those settings still apply.

## Prepare a review on GitHub or GitLab

Leave **Démarrer une revue** or **Ajouter à la revue** checked when saving a comment on the diff. GitHub stores these comments in your [pending review](https://docs.github.com/en/rest/pulls/reviews#submit-a-review-for-a-pull-request) starting in 0.6.0. GitLab stores [private draft notes](https://docs.gitlab.com/api/draft_notes/) starting in 0.5.0. Only the signed-in author can see the text until publication. Use the same account in `gh` or `glab` and your browser.

- **Amber — Brouillon local.** Uncheck the review option and save to keep a comment on this device. Existing drafts from older versions and imported comments stay local until you explicitly include or send them.
- **Blue — Brouillon GitHub or Brouillon GitLab.** Leave the checkbox selected and save, or use the square plus on an existing card. Saving edits updates the same private comment. The square minus, or unchecking and saving, removes that private comment from the service while retaining the text locally. Changes awaiting sync appear in amber.
- **Green — Publié.** **Publier sur GitHub** and **Publier sur GitLab** send a single comment immediately when available. For a review, click **Terminer la revue…** or **Envoyer la revue…**, check the comments you want and choose a decision. Only the final send button publishes this selection. Published cards remain editable.

Cancelling the chooser keeps the drafts. If a save fails, check your permissions and the review in your browser. The editor keeps the text locally. **Rouvrir** in recent reviews uses the local snapshot. To refresh private drafts linked to this snapshot, open the PR or MR from its provider tab or paste its URL. A new revision has a separate selection.

GitLab may show that a review has started. Unchecked private drafts remain in the MR when you send your selection. GitHub sends all pending comments together.

## Send a GitHub review

Sign in with GitHub CLI using `gh auth login --hostname github.com`. Check the active account with `gh auth status`. Open the URL of an open pull request, for example `zed-review https://github.com/owner/project/pull/42`. You can reopen a GitHub review from 0.1.0 without losing its drafts. Opening or importing a review never uploads your local drafts.

- **Commenter** sends only the checked drafts and any general message. At least one is required. This leaves your approval status unchanged.
- **Approuver** allows a decision with or without comments or a general message.
- **Demander des modifications** requires a general message. A selected general comment in a pending GitHub review counts toward this requirement. On your own pull requests you can only comment.

Use the right side of a single diff hunk for an inline comment or a multi-line suggestion. If GitHub omits a patch or the selected range is outside the diff, the draft stays local. Use the general message for feedback about other lines. Zed Review checks the account and both revisions before sending. If the branch changes, open the URL again to review the new revision.

**GitHub sends all comments in a pending review together.** To leave one out, use **−** on its card first. Zed Review checks the account, review, revision, full list of comments and text before submitting. If the pending review contains an extra comment or an existing summary from the website, submission stops. Check the pending review on GitHub. A private comment created elsewhere stays separate from your local cards.

### Draft a review summary

In 0.7.0 and later, open **Envoyer la revue… → + Commentaire général**. Write your comment, leave **Démarrer une revue** or **Ajouter à la revue** checked and save. You can also use **Ajouter un commentaire général…** from the code actions in a source file.

GitHub provides a single private summary for a pending review. Zed Review keeps a separate local copy of each general comment and joins them in the order you added them, with a Markdown horizontal rule between comments. The summary and your inline drafts share the same pending review. The optional **Message final** is appended only when you submit.

- **Modifier** edits one section. **−** removes that section from GitHub and keeps the local copy. **+** adds it back. Removing the last section clears the summary without deleting the pending review or its inline comments.
- Submit from Zed Review. [GitHub users report](https://github.com/orgs/community/discussions/213044) that the website can show an empty summary for a draft created through the API and clear it on submission. Zed Review sends the complete Markdown when you submit. A summary written independently on GitHub is left untouched.
- To correct a published section, use the code actions on the first line of a source file. Zed Review updates the shared summary and preserves the other sections. If the remote text has changed, it keeps your correction locally.

Without a linked pending review, direct publication and sending a selection of local drafts retain the existing workflow. If a send fails, previously sent comments remain published. Check the PR before retrying an uncertain send.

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

For a remote review, provide one top-level field, either `github_url` for the canonical HTTPS URL of a GitHub.com pull request or `gitlab_url` for a GitLab merge request. The commits must match the remote review. GitLab thread IDs cannot be imported into a GitHub review. Omit both fields to keep the review local. Use `warning` for text the reviewer needs to see. Review files are limited to 16 MiB. The import merges new drafts and preserves local edits and publication receipts. Within a review the same original text at the same target is imported once. The import never publishes anything. Check the destination and selected drafts before sending. Use the first line's code actions for general comments and replies.

## Build from source

Check out the `review` branch, install Git, Python 3 and rustup, and run the commands for your system from the repository root. The editor uses the pinned Rust toolchain. The editor and CLI are built separately.

### macOS on Apple Silicon or Intel

Set up the [Zed macOS build dependencies](https://zed.dev/docs/development/macos) including Xcode with the macOS SDK and CMake. Use a native shell on the architecture you want to package. The last command packages the tested app into a disk image with an Applications shortcut, mounts it read-only and verifies the app signature and architecture.

```sh
./script/generate-licenses
python3 review/build-native.py
python3 review/macos/dmg.py --archive target/zed-review-macos-$(uname -m | sed 's/^arm64$/aarch64/').zip --output target
```

### Windows x64

Install the [Zed Windows build dependencies](https://zed.dev/docs/development/windows), Python 3.11 or later and [Inno Setup](https://jrsoftware.org/isinfo.php) 6.3 or later. Run the following in a Visual Studio Developer PowerShell session with the x64 C++ tools.

```powershell
./script/generate-licenses.ps1
python review/build-native.py
python review/windows/installer.py
```

The build first creates and tests a portable ZIP. The installer checks the ZIP and its SHA-256 file before writing the `.exe` and checksum to `target`. On a clean Windows test account, pass `--test` to `installer.py` to install, run the demo, reinstall and uninstall. The test checks that the profile and review files survive both operations.

### Linux x86_64

Install Clang, binutils, jq and the [Zed Linux dependencies](https://zed.dev/docs/development/linux). The upstream `script/linux` installs system packages. Generate dependency notices before building a distributable archive.

```sh
./script/generate-licenses
./review/build
./target/zed-review/install
~/.local/bin/zed-review --help
```

### Releases

The [Zed Review workflow](../.github/workflows/zed-review.yml) tests the review engine on pushes and pull requests. A code push to `review` builds both macOS disk images. For a test build, open the matching [Actions run](https://github.com/roukmoute/zed-review/actions/workflows/zed-review.yml), download the artifact for your Mac and extract its DMG.

Changing the version in `review-core/Cargo.toml` and both lockfiles also builds Windows and Linux and prepares a draft release when all four packages pass. Check the notes and publish the draft to make the direct links public. A manual run can build selected platforms or prepare a full draft on `review`. By default, both Mac packages build on Intel. The Apple Silicon package is cross-compiled and checked for architecture, signatures and dependencies. Select `native_apple_silicon` to build and launch-test it on an ARM64 runner. A matching `review-v*` version tag publishes the packages and SHA-256 files automatically.

## Development

The standalone Cargo workspace in `review-core` owns the library, import, editor dialogs and publication. Source adapters in `source.rs` prepare Git snapshots. The GitHub and GitLab adapters validate the remote destination and both revisions before publication. Local sessions expose no publishing actions. The Zed integration renders diagnostics as native cards and routes gutter gestures to the embedded review server.

```sh
cargo test --locked --manifest-path review-core/Cargo.toml
cargo build --locked --manifest-path review-core/Cargo.toml
python3 review/tests/sources.py review-core/target/debug/review-cli
python3 review/tests/smoke.py review-core/target/debug/review-cli
python3 review/tests/github.py review-core/target/debug/review-cli
```

The Python tests also accept the compiled `target/debug/zed` instead of the standalone harness. They use local Git repositories and simulated clients.
