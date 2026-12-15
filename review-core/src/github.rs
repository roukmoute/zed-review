use super::{Decision, Draft, Publication, Target, formatting, source::Remote};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell};
use std::collections::BTreeMap;
use std::io::Write;
use std::ops::RangeInclusive;
use std::process::{Command, Stdio};

mod drafts;
pub(super) mod submission;
pub(super) mod summary;
pub(super) use drafts::{DraftNote, delete_draft, find_draft, list_drafts, save_draft};

type Hunks = BTreeMap<String, Vec<RangeInclusive<u32>>>;

pub(super) struct PullRequest {
    remote: Remote,
    base: String,
    head: String,
    actor: Cell<Option<u64>>,
    hunks: OnceCell<Hunks>,
}

impl PullRequest {
    pub(super) fn new(url: &str, base: &str, head: &str) -> Result<Self> {
        Ok(Self {
            remote: Remote::github(url)?,
            base: base.into(),
            head: head.into(),
            actor: Cell::new(None),
            hunks: OnceCell::new(),
        })
    }

    fn endpoint(&self) -> String {
        format!("repos/{}/pulls/{}", self.remote.project, self.remote.number)
    }

    fn issue(&self) -> String {
        format!(
            "repos/{}/issues/{}",
            self.remote.project, self.remote.number
        )
    }

    fn validate(&self, decision: Decision) -> Result<u64> {
        let actor = identifier(&get("user")?).context("Compte GitHub introuvable.")?;
        ensure!(
            self.actor.get().is_none_or(|previous| previous == actor),
            "Le compte GitHub a changé pendant l’envoi."
        );
        self.actor.set(Some(actor));
        let metadata = self.remote.github_metadata()?;
        ensure!(
            metadata["head"]["sha"] == self.head && metadata["base"]["sha"] == self.base,
            "La PR a changé depuis cette revue. Actualise-la dans Zed Review."
        );
        if decision != Decision::Comment {
            ensure!(
                identifier(&metadata["user"])? != actor,
                "Sur ta propre PR, tu peux seulement envoyer des commentaires."
            );
        }
        Ok(actor)
    }

    fn fetch_hunks(&self) -> Result<Hunks> {
        let mut hunks = Hunks::new();
        // GitHub caps this endpoint at 3,000 files. An absent patch is not
        // evidence that an arbitrary source line is commentable.
        for page in 1..=30 {
            let response = get(&format!(
                "{}/files?per_page=100&page={page}",
                self.endpoint()
            ))?;
            let files = response.as_array().context("Diff GitHub illisible.")?;
            for file in files {
                if let (Some(name), Some(patch)) =
                    (file["filename"].as_str(), file["patch"].as_str())
                {
                    hunks.insert(name.into(), right_hunks(patch));
                }
            }
            if files.len() < 100 {
                break;
            }
        }
        Ok(hunks)
    }

    fn comment(&self, draft: &Draft) -> Result<(String, Value)> {
        let target = draft.target.as_ref().context("Ancre indisponible.")?;
        check_suggestions(&draft.body, matches!(target, Target::Inline { .. }))?;
        let mut payload = json!({"body":draft.body});
        match target {
            Target::General => Ok((format!("{}/comments", self.issue()), payload)),
            Target::Reply { .. } => bail!("Cette réponse ne correspond pas à un fil GitHub."),
            Target::Inline { path, start, end } => {
                if self.hunks.get().is_none() {
                    self.hunks
                        .set(self.fetch_hunks()?)
                        .map_err(|_| anyhow::anyhow!("Diff GitHub déjà chargé."))?;
                }
                ensure!(
                    start <= end
                        && self
                            .hunks
                            .get()
                            .and_then(|files| files.get(path))
                            .is_some_and(|ranges| ranges
                                .iter()
                                .any(|range| range.contains(start) && range.contains(end))),
                    "{path}:{start}-{end} · Sélectionne des lignes d’un même bloc du diff GitHub."
                );
                payload["commit_id"] = json!(self.head);
                payload["path"] = json!(path);
                payload["line"] = json!(end);
                payload["side"] = json!("RIGHT");
                if start < end {
                    payload["start_line"] = json!(start);
                    payload["start_side"] = json!("RIGHT");
                }
                Ok((format!("{}/comments", self.endpoint()), payload))
            }
        }
    }

    pub(super) fn preflight(&self, drafts: &[Draft], decision: Decision) -> Result<()> {
        self.validate(decision)?;
        for draft in drafts {
            self.comment(draft)?;
        }
        Ok(())
    }

    pub(super) fn publish(
        &self,
        draft: &Draft,
        before: impl FnOnce() -> Result<()>,
    ) -> Result<(String, Option<u64>)> {
        let (endpoint, payload) = self.comment(draft)?;
        // Only hunk coordinates can be cached across a batch. Recheck both
        // revisions immediately before every write, including a final vote.
        let actor = self.validate(Decision::Comment)?;
        let response = send("POST", &endpoint, &payload, before)?;
        let id = self.verify_note(&response, actor, draft)?;
        verify_body(&response, &draft.body)?;
        Ok((id.to_string(), Some(id)))
    }

    pub(super) fn review(
        &self,
        decision: Decision,
        summary: Option<&str>,
        pending: Option<u64>,
        before: impl FnOnce() -> Result<()>,
    ) -> Result<(String, Option<u64>)> {
        let (event, state) = match decision {
            Decision::Approve => ("APPROVE", "APPROVED"),
            Decision::RequestChanges => ("REQUEST_CHANGES", "CHANGES_REQUESTED"),
            Decision::Comment => ("COMMENT", "COMMENTED"),
        };
        let mut payload = json!({"event":event});
        let endpoint = if let Some(id) = pending {
            format!("{}/reviews/{id}/events", self.endpoint())
        } else {
            payload["commit_id"] = json!(self.head);
            format!("{}/reviews", self.endpoint())
        };
        if let Some(body) = summary.filter(|text| !text.trim().is_empty()) {
            check_suggestions(body, false)?;
            payload["body"] = json!(body);
        } else {
            ensure!(
                decision == Decision::Approve
                    || (pending.is_some() && decision == Decision::Comment),
                "Ajoute un message général à cette revue GitHub."
            );
        }
        // The last read of a pending review already checked the account and
        // both revisions. Keep that full comment check as close as possible
        // to the submit request, without more network round trips in between.
        let actor = if pending.is_some() {
            self.actor.get().context("Compte GitHub non vérifié.")?
        } else {
            self.validate(decision)?
        };
        let response = send("POST", &endpoint, &payload, before)?;
        let id = identifier(&response)?;
        ensure!(
            pending.is_none_or(|expected| id == expected)
                && response["user"]["id"] == actor
                && response["state"] == state
                && self.matches_revision(&response),
            "Décision non confirmée. Vérifie la PR sur GitHub."
        );
        if let Some(body) = payload["body"].as_str() {
            verify_body(&response, body)?;
        }
        Ok((id.to_string(), Some(id)))
    }

    fn matches_revision(&self, note: &Value) -> bool {
        matches_url(&note["pull_request_url"], &self.endpoint()) && note["commit_id"] == self.head
    }

    fn verify_note(&self, note: &Value, actor: u64, draft: &Draft) -> Result<u64> {
        let id = identifier(note)?;
        ensure!(
            note["user"]["id"] == actor,
            "Ce commentaire n’appartient pas au compte GitHub connecté."
        );
        let matches = match &draft.target {
            Some(Target::Inline { path, start, end }) => {
                self.matches_revision(note)
                    && note["path"] == *path
                    && note["line"] == *end
                    && note["side"] == "RIGHT"
                    && note["in_reply_to_id"].is_null()
                    && if start < end {
                        note["start_line"] == *start && note["start_side"] == "RIGHT"
                    } else {
                        note["start_line"].is_null()
                    }
            }
            Some(Target::General) if draft.id.starts_with("summary-") => {
                self.matches_revision(note)
            }
            Some(Target::General) => matches_url(&note["issue_url"], &self.issue()),
            _ => false,
        };
        ensure!(
            matches,
            "Le commentaire GitHub ne correspond pas à cette PR ou à ces lignes."
        );
        Ok(id)
    }

    pub(super) fn update(
        &self,
        draft: &Draft,
        publication: &Publication,
        before: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        check_suggestions(
            &draft.body,
            matches!(draft.target, Some(Target::Inline { .. })),
        )?;
        let id = publication
            .note_id
            .filter(|id| *id != 0 && publication.receipt == id.to_string())
            .context("Identifiant de commentaire GitHub invalide.")?;
        let (method, endpoint) = match draft.target {
            Some(Target::Inline { .. }) => (
                "PATCH",
                format!("repos/{}/pulls/comments/{id}", self.remote.project),
            ),
            Some(Target::General) if draft.id.starts_with("summary-") => {
                ("PUT", format!("{}/reviews/{id}", self.endpoint()))
            }
            Some(Target::General) => (
                "PATCH",
                format!("repos/{}/issues/comments/{id}", self.remote.project),
            ),
            _ => bail!("Commentaire GitHub introuvable."),
        };
        let note = get(&endpoint)?;
        let actor = self.validate(Decision::Comment)?;
        ensure!(
            self.verify_note(&note, actor, draft)? == id,
            "Commentaire GitHub introuvable."
        );
        // Retrying an edit after a lost response must not create another note.
        if verify_body(&note, &draft.body).is_ok() {
            return Ok(());
        }
        if draft.id.starts_with("summary-") {
            verify_body(&note, &publication.body).context(
                "Le résumé de la revue a changé sur GitHub. Vérifie la PR avant de le remplacer.",
            )?;
        }
        let response = send(method, &endpoint, &json!({"body":draft.body}), before)?;
        ensure!(
            self.verify_note(&response, actor, draft)? == id,
            "Correction GitHub non confirmée."
        );
        verify_body(&response, &draft.body)
    }
}

fn check_suggestions(body: &str, inline: bool) -> Result<()> {
    for (_, info) in formatting::suggestions(body) {
        ensure!(
            inline,
            "Les suggestions GitHub doivent être placées sur des lignes de code."
        );
        ensure!(
            &*info == "suggestion",
            "Sur GitHub, utilise un bloc suggestion sans décalage de lignes."
        );
    }
    Ok(())
}

fn identifier(value: &Value) -> Result<u64> {
    value["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .context("Identifiant GitHub absent ou invalide.")
}

fn matches_url(url: &Value, endpoint: &str) -> bool {
    url.as_str().is_some_and(|address| {
        address.eq_ignore_ascii_case(&format!("https://api.github.com/{endpoint}"))
    })
}

fn verify_body(note: &Value, body: &str) -> Result<()> {
    ensure!(
        note["body"]
            .as_str()
            .is_some_and(|text| text.replace("\r\n", "\n") == body.replace("\r\n", "\n")),
        "Le texte reçu ne correspond pas au commentaire envoyé. Vérifie la PR sur GitHub."
    );
    Ok(())
}

fn right_hunks(patch: &str) -> Vec<RangeInclusive<u32>> {
    patch
        .lines()
        .filter_map(|line| {
            let header = line.strip_prefix("@@ -")?.split_once(" @@")?.0;
            let (_, new) = header.split_once(" +")?;
            let (start, count) = new.split_once(',').unwrap_or((new, "1"));
            let start = start.parse::<u32>().ok()?;
            let offset = count.parse::<u32>().ok()?.checked_sub(1)?;
            (start > 0).then_some(start..=start.checked_add(offset)?)
        })
        .collect()
}

fn command() -> Command {
    let mut command = crate::engine::api_command("gh");
    command
        .args(["api", "--hostname", "github.com"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

pub(super) fn get(endpoint: &str) -> Result<Value> {
    let output = command()
        .arg(endpoint)
        .output()
        .context("Impossible de lancer gh. Vérifie que GitHub CLI est installé.")?;
    ensure!(
        output.status.success(),
        "Lecture GitHub impossible. Vérifie tes droits et la connexion de gh."
    );
    serde_json::from_slice(&output.stdout).context("Réponse GitHub illisible.")
}

#[derive(Debug)]
struct Rejected(&'static str);

impl std::fmt::Display for Rejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

pub(super) fn rejected(error: &anyhow::Error) -> bool {
    error.is::<Rejected>()
}

fn send(
    method: &str,
    endpoint: &str,
    payload: &Value,
    before: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let bytes = serde_json::to_vec(payload)?;
    let mut request = command();
    request
        .args([
            "--method",
            method,
            "--input",
            "-",
            "--header",
            "Content-Type: application/json",
            "--include",
            endpoint,
        ])
        .stdin(Stdio::piped());
    before()?;
    let mut child = match request.spawn() {
        Ok(child) => child,
        Err(_) => bail!(Rejected(
            "Impossible de lancer gh. Vérifie que GitHub CLI est installé."
        )),
    };
    let written = child
        .stdin
        .take()
        .context("Entrée de gh indisponible.")?
        .write_all(&bytes);
    let response = child
        .wait_with_output()
        .context("Réponse de gh indisponible.")?;
    let body = response_body(&response.stdout)?;
    written.context("Envoi interrompu. Vérifie la PR sur GitHub.")?;
    if endpoint == "graphql" {
        return drafts::graphql_data(body, response.status.success());
    }
    ensure!(
        response.status.success(),
        "Envoi non confirmé. Vérifie la PR sur GitHub."
    );
    serde_json::from_slice(body).context("Réponse GitHub illisible. Vérifie la PR.")
}

fn response_body(output: &[u8]) -> Result<&[u8]> {
    if !output.starts_with(b"HTTP/") {
        return Ok(output);
    }
    let response = std::str::from_utf8(output).context("Réponse GitHub illisible.")?;
    match response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
    {
        Some(200..=299) => {}
        Some(401 | 403 | 404) => bail!(Rejected(
            "GitHub a refusé la requête. Vérifie le compte et les droits de gh sur ce dépôt."
        )),
        Some(400 | 409 | 410 | 422) => bail!(Rejected(
            "GitHub a refusé l’envoi. Vérifie le diff et les éventuelles revues en attente sur la PR."
        )),
        Some(429) => bail!(Rejected("Limite GitHub atteinte. Réessaie plus tard.")),
        _ => bail!("Envoi non confirmé. Vérifie la PR sur GitHub."),
    }
    let (_, body) = response
        .split_once("\r\n\r\n")
        .or_else(|| response.split_once("\n\n"))
        .context("Réponse GitHub incomplète.")?;
    Ok(body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Result<PullRequest> {
        PullRequest::new("https://github.com/acme/demo/pull/42", "base", "head")
    }

    fn inline(start: u32, end: u32) -> Draft {
        Draft {
            body: "Vérifie ceci.".into(),
            target: Some(Target::Inline {
                path: "src/lib.rs".into(),
                start,
                end,
            }),
            ..Draft::default()
        }
    }

    #[test]
    fn inline_payload_preserves_exact_right_side_coordinates() -> Result<()> {
        let request = request()?;
        let patch = "@@ -1 +1,2 @@ fn example()\n one\n+two\n@@ -12,2 +13,0 @@\n-a\n-b\n@@ -25 +24 @@\n-a\n+b";
        let ranges = right_hunks(patch);
        assert_eq!(ranges, vec![1..=2, 24..=24]);
        request
            .hunks
            .get_or_init(|| Hunks::from([("src/lib.rs".into(), ranges)]));
        let (endpoint, payload) = request.comment(&inline(1, 2))?;
        assert_eq!(endpoint, "repos/acme/demo/pulls/42/comments");
        assert_eq!(
            payload,
            json!({"body":"Vérifie ceci.","path":"src/lib.rs","line":2,"side":"RIGHT",
            "start_line":1,"start_side":"RIGHT","commit_id":"head"})
        );
        let (_, single) = request.comment(&inline(24, 24))?;
        assert!(single.get("start_line").is_none() && single.get("start_side").is_none());
        assert_eq!(single["line"], 24);
        for (start, end) in [(0, 1), (1, 3), (2, 1), (2, 24), (13, 13)] {
            assert!(request.comment(&inline(start, end)).is_err());
        }
        Ok(())
    }

    #[test]
    fn receipts_must_match_actor_pull_request_and_selected_lines() -> Result<()> {
        let request = request()?;
        let draft = inline(1, 2);
        let note = json!({"id":8, "body":"Vérifie ceci.", "user":{"id":7}, "commit_id":"head",
                "pull_request_url":"https://api.github.com/repos/Acme/demo/pulls/42",
                "path":"src/lib.rs", "line":2, "side":"RIGHT", "start_line":1, "start_side":"RIGHT"});
        assert_eq!(request.verify_note(&note, 7, &draft)?, 8);
        assert!(request.verify_note(&note, 8, &draft).is_err());
        assert!(request.verify_note(&note, 7, &inline(2, 2)).is_err());
        for (field, replacement) in [
            ("id", json!(0)),
            ("commit_id", json!("different")),
            ("line", json!(3)),
            ("side", json!("LEFT")),
            ("start_line", json!(2)),
            ("start_side", json!("LEFT")),
            ("path", json!("other.rs")),
            ("in_reply_to_id", json!(5)),
            (
                "pull_request_url",
                json!("https://api.github.com/repos/acme/demo/pulls/43"),
            ),
        ] {
            let mut other = note.clone();
            other[field] = replacement;
            assert!(request.verify_note(&other, 7, &draft).is_err(), "{field}");
        }
        Ok(())
    }

    #[test]
    fn general_notes_do_not_share_review_receipts() -> Result<()> {
        let request = request()?;
        let draft = Draft {
            target: Some(Target::General),
            body: "Avis".into(),
            ..Draft::default()
        };
        let note = json!({"id":8, "user":{"id":7}, "issue_url":"https://api.github.com/repos/acme/demo/issues/42"});
        let review = json!({"id":8, "user":{"id":7}, "pull_request_url":"https://api.github.com/repos/acme/demo/pulls/42","commit_id":"head"});
        assert_eq!(
            request.comment(&draft)?.0,
            "repos/acme/demo/issues/42/comments"
        );
        assert_eq!(request.verify_note(&note, 7, &draft)?, 8);
        assert!(request.verify_note(&review, 7, &draft).is_err());
        let summary = Draft {
            id: "summary-xyz".into(),
            ..draft
        };
        assert_eq!(request.verify_note(&review, 7, &summary)?, 8);
        assert!(request.verify_note(&note, 7, &summary).is_err());
        Ok(())
    }

    #[test]
    fn only_a_confirmed_rejection_allows_a_retry() -> Result<()> {
        for status in [401, 403, 404, 409, 422, 429, 500, 502, 504] {
            let response = format!("HTTP/2.0 {status} Error\nX-Header: value\n\n{{}}");
            let error = response_body(response.as_bytes()).expect_err("HTTP error");
            assert_eq!(rejected(&error), status < 500);
        }
        assert_eq!(
            response_body(b"HTTP/2.0 201 Created\nHeader: value\n\n{}")?,
            b"{}"
        );
        assert_eq!(response_body(b"HTTP/1.1 200 OK\r\n\r\n{}")?, b"{}");
        Ok(())
    }

    #[test]
    fn github_suggestions_use_the_selected_inline_range() -> Result<()> {
        let suggestion = "```suggestion\nreplacement\n```";
        check_suggestions(suggestion, true)?;
        assert!(check_suggestions(suggestion, false).is_err());
        assert!(check_suggestions("```suggestion:-0+2\nreplacement\n```", true).is_err());
        check_suggestions(&format!("````markdown\n{suggestion}\n````"), false)?;
        Ok(())
    }
}
