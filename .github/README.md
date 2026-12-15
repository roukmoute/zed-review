# Zed Review

Review code in the editor, keep your notes next to the lines they describe and follow symbols with your language server. Zed Review is an independent fork of [Zed 1.32.0](https://github.com/zed-industries/zed/tree/v1.32.0) for macOS, Windows and Linux. It has a separate launcher, profile and review library. The review interface is in French.

![Zed Review showing a suggested change below a line of JavaScript](../review/example.png)

| Open a review from | What you can do | Requirements |
| --- | --- | --- |
| Local Git repository | Select two revisions, annotate code and export Markdown | Git |
| GitHub.com pull request | Save private GitHub review comments, publish a review, update a published note, approve or request changes | Git access and authenticated `gh` |
| GitLab merge request | Save private GitLab drafts, publish selected comments, update a published note, approve or request changes | Git access and authenticated `glab` for the host |
| [JSON import](../review/README.md#import-drafts) | Bring in draft comments from another tool | A local repository containing both commits |

Every review supports local drafts and Markdown export. Opening a remote review downloads the code without posting comments or importing discussion history.

## Get started

Choose a download below for the [latest release](https://github.com/roukmoute/zed-review/releases/latest). Install Git and check that `git --version` works. **Zed Review** includes its own editor. The demo needs no hosting account and sends no comments.

| System | Download | Checksum |
| --- | --- | --- |
| Windows x64 | [Installer (.exe)](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-windows-x86_64.exe) | [SHA-256](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-windows-x86_64.exe.sha256) |
| macOS, Apple Silicon (M series) | [Disk image (.dmg)](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-macos-aarch64.dmg) | [SHA-256](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-macos-aarch64.dmg.sha256) |
| macOS, Intel | [Disk image (.dmg)](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-macos-x86_64.dmg) | [SHA-256](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-macos-x86_64.dmg.sha256) |
| Linux x86_64 | [Archive (.tar.gz)](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-linux-x86_64.tar.gz) | [SHA-256](https://github.com/roukmoute/zed-review/releases/latest/download/zed-review-linux-x86_64.tar.gz.sha256) |

### macOS

Open the disk image, drag **Zed Review.app** onto **Applications**, then eject the image. Launch Zed Review from Applications. The app has an ad hoc signature and has not been notarized by Apple. [Gatekeeper](https://support.apple.com/en-us/102445) may block the first launch.

To verify the download, save the matching checksum in the same folder and run `shasum -a 256 -c zed-review-macos-aarch64.dmg.sha256`. For Intel, replace `aarch64` with `x86_64`. To try the demo, run this command in Terminal.

```sh
"/Applications/Zed Review.app/Contents/MacOS/zed-review" --demo
```

### Windows

Run **zed-review-windows-x86_64.exe**, then open **Zed Review** from the Start menu. The installer works for your Windows account without administrator privileges. It is unsigned, so [SmartScreen](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation) may show a warning.

To verify the download, compare the result of `Get-FileHash .\zed-review-windows-x86_64.exe -Algorithm SHA256` with the matching checksum. To try the demo from the default installation, run this command in PowerShell.

```powershell
& "$env:LOCALAPPDATA\Programs\Zed Review\zed-review.exe" --demo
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
2. Write a comment, try **Suggestion** or preview the Markdown. **Ctrl+S** (**Cmd+S** on macOS) saves according to the review checkbox. Click the pencil on a card to edit it.
3. Close the last editor window to return to **Revues récentes**. Choose **Rouvrir** to resume a review or **Copier en Markdown** to copy it. The command line also supports `--list`, `--open ID` and `--export ID`.
4. On a GitHub PR or GitLab MR, leave **Démarrer une revue** or **Ajouter à la revue** checked and save a comment on the diff. The amber **Brouillon local** turns blue (**Brouillon GitHub** or **Brouillon GitLab**) when the service confirms the private save. Click the square plus on an imported or local comment to send it privately. The square minus removes its private copy from the service and keeps it locally.
5. **Terminer la revue…** saves the current draft and opens the same chooser as **Envoyer la revue…** in the toolbar. Included drafts are already checked. Choose **Commenter**, **Approuver** or **Demander des modifications**. Only the final send button publishes this selection. Cancel to continue later.

For feedback on the whole PR, open **Envoyer la revue… → + Commentaire général**. Leave the review box checked to save privately. Zed Review combines general comments into one [GitHub review summary](../review/README.md#draft-a-review-summary) in the order you add them and keeps each local copy editable. Use **Modifier**, **+** and **−** to manage individual sections. Submit from Zed Review because GitHub’s web form can omit the draft summary.

To keep a draft separate, uncheck the review option and save. **Publier sur GitHub** and **Publier sur GitLab** send a single comment immediately when available. GitLab lets you leave unchecked drafts in the MR. GitHub sends the entire pending review together, so use the square minus to keep any comments for later before sending. Zed Review stops if it finds an extra comment or summary on GitHub. Published cards stay visible in green. To correct one, click the pencil and then **Mettre à jour**.

![GitHub review dialog with one selected draft and a request for changes](../review/github.png)

On GitHub, include a general message when requesting changes. You can approve without a message. On your own pull requests, choose **Commenter**. On GitHub the pending review, summary and decision are submitted together. If a send fails, previously sent comments remain published.

See the [review guide](../review/README.md) for data locations, import format, installation from source and tests.

## Project

Zed Review is maintained independently of Zed Industries and is not an official release or an endorsed product. Zed is a trademark of Zed Industries. This fork adds the review engine, editor integration and packaging on 2026-12-14. The review engine is licensed under GPL-3.0-or-later. See [LICENSE-GPL](../LICENSE-GPL), [LICENSE-APACHE](../LICENSE-APACHE) and the [Inter font license](../review-core/assets/Inter-LICENSE.txt).
