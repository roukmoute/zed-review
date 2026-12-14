# Zed Review

Review code in the editor, keep your notes next to the lines they describe and follow symbols with your language server. This is an independent Linux fork of [Zed 1.32.0](https://github.com/zed-industries/zed/tree/v1.32.0). It has a separate launcher, profile and review library. The review interface is in French.

![Zed Review showing a suggested change below a line of JavaScript](../review/example.png)

| Open a review from | What you can do | Requirements |
| --- | --- | --- |
| Local Git repository | Select two revisions, annotate code and export Markdown | Git |
| GitHub.com pull request | Annotate, publish selected comments, update a published note, approve or request changes | Git access and authenticated `gh` |
| GitLab merge request | Annotate, publish selected comments, update a published note, approve or request changes | Git access and authenticated `glab` for the host |
| [JSON import](../review/README.md#import-drafts) | Bring in draft comments from another tool | A local repository containing both commits |

Every review supports local drafts and Markdown export. Opening a remote review downloads the code without posting comments or importing discussion history.

## Get started

Download the Linux x86_64 archive and checksum from [Releases](https://github.com/roukmoute/zed-review/releases). In the download directory, run the following commands with Git, Python 3 and the standard Linux desktop libraries installed.

```sh
sha256sum --check zed-review-linux-x86_64.tar.gz.sha256
tar -xzf zed-review-linux-x86_64.tar.gz
./zed-review/install
~/.local/bin/zed-review --demo
```

The installer checks for missing shared libraries. A Vulkan-capable graphics stack is needed for Zed. Launch **Zed Review** from the application menu or run `zed-review` to open the library. You can try the included example without a hosting account. When Zed asks about project trust, review the project before granting trust. Language servers start after you trust the checkout.

```sh
zed-review .
zed-review ~/code/my-project --base main --head feature
zed-review https://github.com/owner/project/pull/42
zed-review https://gitlab.example/team/project/-/merge_requests/12
```

By default a local review compares HEAD with its first parent. An independent checkout opens on the first anchored comment or a changed file. Only committed files are included. Keep this checkout clean and edit your source in its original working directory.

## Review a change

1. Hover over the left margin and click **+**, drag it across several lines, or select code and click **+** on the selection.
2. Write a comment, try **Suggestion** or preview the Markdown. **Ctrl+S** saves a local draft. Click the pencil on a card to edit it.
3. Reopen the library and choose **Copier en Markdown** to copy the review. The command line also supports `--list`, `--open ID` and `--export ID`.
4. **Publier sur GitHub** or **Publier sur GitLab** sends one comment immediately. Its card stays visible. To correct it, click the pencil and then **Mettre à jour**.
5. For a group of comments or a decision, click **Envoyer la revue…**. Select the drafts you want to send and choose **Commenter**, **Approuver** or **Demander des modifications**. All drafts start unchecked. The final button sends your selection immediately.

![GitHub review dialog with one selected draft and a request for changes](../review/github.png)

On GitHub, include a general message when requesting changes. You can approve without a message. On your own pull requests, choose **Commenter**. Zed Review sends the selected comments one by one before submitting the decision. If a send fails, previously sent comments remain published.

See the [review guide](../review/README.md) for data locations, import format, installation from source and tests.

## Project

Zed Review is maintained independently of Zed Industries and is not an official release or an endorsed product. Zed is a trademark of Zed Industries. This fork adds the review engine, editor integration and packaging on 2026-12-14. The review engine is licensed under GPL-3.0-or-later. See [LICENSE-GPL](../LICENSE-GPL), [LICENSE-APACHE](../LICENSE-APACHE) and the [Inter font license](../review-core/assets/Inter-LICENSE.txt).
