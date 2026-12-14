# Zed Review

Review code in the editor, keep your notes next to the lines they describe and follow symbols with your language server. Zed Review is an independent fork of [Zed 1.32.0](https://github.com/zed-industries/zed/tree/v1.32.0) for macOS, Windows and Linux. It has a separate launcher, profile and review library. The review interface is in French.

![Zed Review showing a suggested change below a line of JavaScript](../review/example.png)

| Open a review from | What you can do | Requirements |
| --- | --- | --- |
| Local Git repository | Select two revisions, annotate code and export Markdown | Git |
| GitHub.com pull request | Annotate, publish selected comments, update a published note, approve or request changes | Git access and authenticated `gh` |
| GitLab merge request | Annotate, publish selected comments, update a published note, approve or request changes | Git access and authenticated `glab` for the host |
| [JSON import](../review/README.md#import-drafts) | Bring in draft comments from another tool | A local repository containing both commits |

Every review supports local drafts and Markdown export. Opening a remote review downloads the code without posting comments or importing discussion history.

## Get started

Download the archive for your computer and its matching `.sha256` file from [Releases](https://github.com/roukmoute/zed-review/releases). Install Git and check that `git --version` works. **Zed Review** includes its own editor. The demo needs no hosting account and sends no comments.

| System | Prebuilt archive name |
| --- | --- |
| macOS, Apple Silicon (M series) | `zed-review-macos-aarch64.zip` |
| macOS, Intel | `zed-review-macos-x86_64.zip` |
| Windows x64 | `zed-review-windows-x86_64.zip` |
| Linux x86_64 | `zed-review-linux-x86_64.tar.gz` |

### macOS

If the release has no prebuilt ZIP for your Mac, the [macOS source kit for 0.2.1](https://github.com/roukmoute/zed-review/releases/download/v0.2.1/zed-review-macos-source.zip) builds either version locally. Check the download with `shasum -a 256 -c zed-review-macos-source.zip.sha256`, extract the folder and read `README.txt`. Run `Build Zed Review.command` on your Mac with Xcode, Git, rustup, Python 3 and CMake installed. This downloads dependencies, compiles the editor and creates a ZIP for the current machine. See the [build guide](../review/README.md#macos-on-apple-silicon-or-intel).

For a prebuilt ZIP, in the download directory run `shasum -a 256 -c zed-review-macos-aarch64.zip.sha256` for Apple Silicon, or substitute `x86_64` for Intel. Unzip the archive and move **Zed Review.app** into **Applications**. The app has an ad hoc signature and has not been notarized by Apple. [Gatekeeper](https://support.apple.com/en-us/102445) may block the first launch.

```sh
"/Applications/Zed Review.app/Contents/MacOS/zed-review" --demo
```

### Windows

Install Git for Windows with `git` on your PATH. In PowerShell, compare the result of `Get-FileHash .\zed-review-windows-x86_64.zip -Algorithm SHA256` with the checksum in the matching file. Extract the entire archive and open **zed-review.exe** inside the **zed-review** folder. Keep the **app** subfolder next to the launcher. The launcher is unsigned, so [SmartScreen](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation) may show a warning. To try the demo, open PowerShell in the extracted **zed-review** folder.

```powershell
.\zed-review.exe --demo
```

### Linux

Install Python 3 and a Vulkan-capable graphics stack. In the download directory, run the following commands. The installer checks for missing shared libraries and creates an application menu entry.

```sh
sha256sum --check zed-review-linux-x86_64.tar.gz.sha256
tar -xzf zed-review-linux-x86_64.tar.gz
./zed-review/install
~/.local/bin/zed-review --demo
```

### Open a review

Launch **Zed Review** to open your recent reviews. Starting with 0.4.0, select **GitLab** or **GitHub** in the sidebar, pick a repository and click a merge request or pull request. You can also paste a review link, repository URL or GitLab server address at the top. In the editor, click **Revues** to browse the current repository again.

The [review browser guide](../review/README.md#find-a-review) covers search, filters and archived changes. To use the command line, replace `zed-review` below with your platform's launcher path from the demo command above. When Zed asks about project trust, review the project before granting trust. Language servers start after you trust the checkout.

```sh
zed-review --browse
zed-review .
zed-review ~/code/my-project --base main --head feature
zed-review https://github.com/owner/project/pull/42
zed-review https://gitlab.example/team/project/-/merge_requests/12
```

By default a local review compares HEAD with its first parent. An independent checkout opens on the first anchored comment or a changed file. Only committed files are included. Keep this checkout clean and edit your source in its original working directory.

## Review a change

1. Hover over the left margin and click **+**, drag it across several lines, or select code and click **+** on the selection.
2. Write a comment, try **Suggestion** or preview the Markdown. **Ctrl+S** (**Cmd+S** on macOS) saves a local draft. Click the pencil on a card to edit it.
3. Reopen the library and choose **Copier en Markdown** to copy the review. The command line also supports `--list`, `--open ID` and `--export ID`.
4. On a GitHub pull request or GitLab merge request, leave **Démarrer une revue** checked when saving the first comment. New comments then default to **Ajouter à la revue**. Use the square plus or minus on a card to include or remove an existing draft. Imported comments start outside the selection.
5. **Terminer la revue…** saves the current draft and opens the same chooser as **Envoyer la revue…** in the toolbar. Included drafts appear first, already checked. Choose **Commenter**, **Approuver** or **Demander des modifications**. Only the final send button publishes this selection. Cancel to continue later.

To keep a draft separate, uncheck the review option and save. This also exposes **Publier sur GitHub** or **Publier sur GitLab** for sending one comment immediately. Published cards stay visible. To correct one, click the pencil and then **Mettre à jour**.

![GitHub review dialog with one selected draft and a request for changes](../review/github.png)

On GitHub, include a general message when requesting changes. You can approve without a message. On your own pull requests, choose **Commenter**. Zed Review sends the selected comments one by one before submitting the decision. If a send fails, previously sent comments remain published.

See the [review guide](../review/README.md) for data locations, import format, installation from source and tests.

## Project

Zed Review is maintained independently of Zed Industries and is not an official release or an endorsed product. Zed is a trademark of Zed Industries. This fork adds the review engine, editor integration and packaging on 2026-12-14. The review engine is licensed under GPL-3.0-or-later. See [LICENSE-GPL](../LICENSE-GPL), [LICENSE-APACHE](../LICENSE-APACHE) and the [Inter font license](../review-core/assets/Inter-LICENSE.txt).
