use super::{Decision, Draft, Publication, Target, formatting};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use url::{Position, Url};

mod drafts;
pub(super) use drafts::{
    DraftNote, delete_draft, find_draft, list_drafts, publish_draft, save_draft,
};

const MAX_OFFSET: u32 = 100;

pub(super) fn suggestion_block(source: &str, diff: &str, start: u32, end: u32) -> Option<String> {
    // GitLab allows up to 100 lines on each side of the discussion line.
    let first = start.max(end.saturating_sub(MAX_OFFSET));
    let last = end.min(start.saturating_add(MAX_OFFSET));
    if start == 0 || first > last {
        return None;
    }
    let line = anchor(diff, first, last).map_or(first, |(new, _)| new);
    let tag = format!("suggestion:-{}+{}", line - start, end - line);
    formatting::suggestion_block(source, start, end, &tag)
}

pub(super) fn publish(
    url: &str,
    base: &str,
    head: &str,
    target: &Target,
    body: &str,
    diffs: Option<&[u8]>,
    before_post: impl FnOnce() -> Result<()>,
) -> Result<(String, Option<u64>)> {
    let url = Url::parse(url).context("URL GitLab invalide")?;
    MergeRequest::new(Path::new("glab"), &url)?.publish(
        base,
        head,
        target,
        body,
        diffs,
        before_post,
    )
}

pub(super) fn update(
    url: &str,
    base: &str,
    head: &str,
    target: &Target,
    publication: &Publication,
    body: &str,
    before_put: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let url = Url::parse(url).context("URL GitLab invalide")?;
    MergeRequest::new(Path::new("glab"), &url)?.update(
        base,
        head,
        &NoteEdit {
            target,
            receipt: &publication.receipt,
            note_id: publication.note_id,
            previous: &publication.body,
            body,
        },
        before_put,
    )
}

struct NoteEdit<'a> {
    target: &'a Target,
    receipt: &'a str,
    note_id: Option<u64>,
    previous: &'a str,
    body: &'a str,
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

pub(crate) fn snapshot(url: &Url) -> Result<Value> {
    MergeRequest::new(Path::new("glab"), url)?.snapshot()
}

fn command(glab: &Path, url: &Url) -> Command {
    let host = &url[Position::BeforeHost..Position::AfterPort];
    let mut cmd = crate::engine::api_command(glab);
    configure_account(&mut cmd, url);
    cmd.arg("api")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // glab 1.73 rejects a port in --hostname but accepts it in GITLAB_HOST.
    if url.port().is_none() {
        cmd.args(["--hostname", host]);
    }
    cmd
}

pub(super) fn configure_account(cmd: &mut Command, url: &Url) {
    cmd.env(
        "GITLAB_HOST",
        &url[Position::BeforeHost..Position::AfterPort],
    )
    .env("GLAB_SEND_TELEMETRY", "false")
    .env("GLAB_NO_UPDATE_NOTIFIER", "1");
    // A pasted self-hosted URL must not receive a global token meant
    // for another instance. Let glab look up the account for this host.
    for key in [
        "GITLAB_TOKEN",
        "GITLAB_ACCESS_TOKEN",
        "OAUTH_TOKEN",
        "CI_JOB_TOKEN",
    ] {
        cmd.env_remove(key);
    }
}

pub(super) fn get(glab: &Path, url: &Url, endpoint: &str, paginate: bool) -> Result<Vec<u8>> {
    let mut cmd = command(glab, url);
    if paginate {
        cmd.arg("--paginate");
    }
    let response = cmd
        .arg(endpoint)
        .output()
        .context("Impossible de lancer glab")?;
    ensure!(
        response.status.success(),
        "Lecture GitLab impossible. Vérifie la connexion et l’authentification de glab sur {}.",
        &url[Position::BeforeHost..Position::AfterPort]
    );
    Ok(response.stdout)
}

struct MergeRequest<'a> {
    glab: &'a Path,
    url: &'a Url,
    project: &'a str,
    iid: u64,
    endpoint: String,
}

impl<'a> MergeRequest<'a> {
    fn new(glab: &'a Path, url: &'a Url) -> Result<Self> {
        let (project, iid) = url
            .path()
            .trim_matches('/')
            .rsplit_once("/-/merge_requests/")
            .context("URL de MR GitLab attendue")?;
        let iid: u64 = iid.parse().context("Numéro de MR invalide")?;
        let endpoint = format!(
            "projects/{}/merge_requests/{iid}",
            project.replace('/', "%2F")
        );
        Ok(Self {
            glab,
            url,
            project,
            iid,
            endpoint,
        })
    }

    fn get(&self, endpoint: &str, paginate: bool) -> Result<Vec<u8>> {
        get(self.glab, self.url, endpoint, paginate)
    }

    fn diffs(&self) -> Result<Vec<u8>> {
        self.get(&format!("{}/diffs?per_page=100", self.endpoint), true)
    }

    fn snapshot(&self) -> Result<Value> {
        let metadata: Value = serde_json::from_slice(&self.get(&self.endpoint, false)?)
            .context("MR GitLab illisible")?;
        ensure!(
            metadata["web_url"] == self.url.as_str() && metadata["iid"] == self.iid,
            "La MR retournée par GitLab ne correspond pas à cette revue."
        );
        Ok(metadata)
    }

    fn refs(&self, base: &str, head: &str) -> Result<Value> {
        Self::checked_refs(&mut self.snapshot()?, base, head)
    }

    fn checked_refs(metadata: &mut Value, base: &str, head: &str) -> Result<Value> {
        ensure!(
            metadata["state"] == "opened",
            "Cette MR n’est plus ouverte."
        );
        let refs = metadata["diff_refs"].take();
        ensure!(
            refs["head_sha"] == head
                && refs["base_sha"] == base
                && (metadata["sha"].is_null() || metadata["sha"] == head),
            "La MR a changé depuis cette revue. Actualise-la dans Zed Review."
        );
        Ok(refs)
    }

    fn comment(
        &self,
        target: &Target,
        body: &str,
        diffs: &[u8],
        refs: &Value,
        include_range: bool,
    ) -> Result<(String, Value)> {
        let mut endpoint = format!("{}/discussions", self.endpoint);
        let mut payload = json!({"body": body});
        match target {
            Target::General => {}
            Target::Reply { discussion } => {
                ensure!(
                    !discussion.is_empty() && discussion.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Identifiant du fil GitLab invalide."
                );
                endpoint.push_str(&format!("/{discussion}/notes"));
            }
            Target::Inline { path, start, end } => {
                let mut anchor = position(diffs, path, *start, *end, body, include_range)?;
                let start_sha = refs["start_sha"]
                    .as_str()
                    .context("Révision cible GitLab absente")?;
                ensure!(
                    refs["head_sha"]
                        .as_str()
                        .is_some_and(|head| start_sha.len() == head.len())
                        && start_sha.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Révision cible GitLab invalide."
                );
                for key in ["base_sha", "head_sha", "start_sha"] {
                    anchor[key] = refs[key].clone();
                }
                payload["position"] = anchor;
            }
        }
        Ok((endpoint, payload))
    }

    fn publish(
        &self,
        base: &str,
        head: &str,
        target: &Target,
        body: &str,
        diffs: Option<&[u8]>,
        before_post: impl FnOnce() -> Result<()>,
    ) -> Result<(String, Option<u64>)> {
        let fetched;
        let diffs = match (diffs, target) {
            (Some(diffs), _) => diffs,
            (None, Target::Inline { .. }) => {
                fetched = self.diffs()?;
                &fetched
            }
            _ => &[][..],
        };
        // Sharing a diff across a batch must never skip the per-comment HEAD check.
        let refs = self.refs(base, head)?;
        let (endpoint, payload) = self.comment(target, body, diffs, &refs, false)?;
        let posted = self.post(&endpoint, &payload, false, before_post)?;
        let receipt = match &posted["id"] {
            Value::String(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) => {
                id.clone()
            }
            Value::Number(id) if id.is_u64() => id.to_string(),
            _ => bail!("Aucun identifiant retourné. Vérifie la MR dans GitLab."),
        };
        let note_id = match target {
            Target::Reply { .. } => posted["id"].as_u64(),
            _ => posted["notes"][0]["id"].as_u64(),
        };
        Ok((receipt, note_id))
    }

    fn update(
        &self,
        base: &str,
        head: &str,
        edit: &NoteEdit<'_>,
        before_put: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        // A thread creation returns its discussion ID. A reply instead
        // returns the numeric ID of the new note within an existing thread.
        let (discussion, reply) = match edit.target {
            Target::Reply { discussion } => {
                let id = edit
                    .receipt
                    .parse::<u64>()
                    .context("Identifiant de réponse GitLab invalide.")?;
                (discussion.as_str(), Some(id))
            }
            _ => (edit.receipt, None),
        };
        ensure!(
            !discussion.is_empty() && discussion.bytes().all(|b| b.is_ascii_hexdigit()),
            "Identifiant du fil GitLab invalide."
        );
        let endpoint = format!("{}/discussions/{discussion}", self.endpoint);
        let user: Value = serde_json::from_slice(&self.get("user", false)?)?;
        let author = user["id"].as_u64().context("Compte GitLab introuvable.")?;
        let thread: Value = serde_json::from_slice(&self.get(&endpoint, false)?)?;
        ensure!(
            thread["id"] == discussion,
            "Le fil GitLab ne correspond pas à cette revue."
        );
        let notes = thread["notes"]
            .as_array()
            .context("Fil GitLab illisible.")?;
        let note = match reply {
            Some(id) => notes.iter().find(|note| note["id"] == id),
            None => notes.first(),
        }
        .context("Commentaire introuvable dans ce fil GitLab.")?;
        let id = note["id"]
            .as_u64()
            .filter(|id| *id != 0)
            .context("Identifiant de commentaire GitLab invalide.")?;
        ensure!(
            edit.note_id.is_none_or(|expected| id == expected),
            "La note d’origine a disparu de ce fil GitLab."
        );
        ensure!(
            note["system"] != true && note["author"]["id"] == author,
            "Ce commentaire n’appartient pas au compte GitLab connecté."
        );
        let position = &note["position"];
        match edit.target {
            Target::Inline { path, start, end } => {
                let line = position["new_line"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .context("Ligne du commentaire GitLab introuvable.")?;
                ensure!(
                    position["new_path"] == *path
                        && (*start..=*end).contains(&line)
                        && position["head_sha"] == head
                        && position["base_sha"] == base,
                    "L’ancre de ce commentaire a changé sur GitLab."
                );
                ensure!(
                    suggestion_anchor(edit.body, *start, *end)?.is_none_or(|anchor| anchor == line),
                    "Cette suggestion déplacerait l’ancre du commentaire publié."
                );
            }
            Target::General => ensure!(
                position.is_null(),
                "Ce fil GitLab ne correspond pas à une discussion générale."
            ),
            Target::Reply { .. } => {}
        }
        self.refs(base, head)?;
        // A previous PUT may have succeeded even if its response was lost.
        if note["body"] == edit.body {
            return Ok(());
        }
        // Legacy thread receipts did not include a note id. A surviving reply
        // must never be treated as the original solely because it is first.
        ensure!(
            edit.note_id.is_some() || reply.is_some() || note["body"] == edit.previous,
            "Impossible d’identifier la note d’origine. Vérifie le fil sur GitLab."
        );
        let result = self.send(
            "PUT",
            &format!("{endpoint}/notes/{id}"),
            &json!({"body":edit.body}),
            false,
            before_put,
        )?;
        ensure!(
            result["id"] == id && result["body"] == edit.body && result["author"]["id"] == author,
            "Modification non confirmée. Vérifie le commentaire dans GitLab."
        );
        Ok(())
    }

    fn post(
        &self,
        endpoint: &str,
        payload: &Value,
        include_status: bool,
        before_post: impl FnOnce() -> Result<()>,
    ) -> Result<Value> {
        self.send("POST", endpoint, payload, include_status, before_post)
    }

    fn send(
        &self,
        method: &str,
        endpoint: &str,
        payload: &Value,
        include_status: bool,
        before_send: impl FnOnce() -> Result<()>,
    ) -> Result<Value> {
        let bytes = serde_json::to_vec(payload)?;
        let mut request = command(self.glab, self.url);
        if include_status {
            request.arg("--include");
        }
        request
            .args([
                "--method",
                method,
                "--header",
                "Content-Type: application/json",
                "--input",
                "-",
                endpoint,
            ])
            .stdin(Stdio::piped());
        before_send()?;
        let is_draft = endpoint
            .strip_prefix(&self.endpoint)
            .is_some_and(|suffix| suffix.starts_with("/draft_notes"));
        let mut child = match request.spawn() {
            Ok(child) => child,
            Err(_) if is_draft => bail!(Rejected("Impossible de lancer glab.")),
            Err(error) => return Err(error).context("Impossible de lancer glab"),
        };
        let sent = child
            .stdin
            .take()
            .context("Entrée de glab indisponible")?
            .write_all(&bytes);
        let result = child
            .wait_with_output()
            .context("Réponse de glab indisponible")?;
        let mut body = result.stdout.as_slice();
        if include_status && body.starts_with(b"HTTP/") {
            let response = std::str::from_utf8(body).context("Réponse GitLab illisible")?;
            let status = response
                .split_whitespace()
                .nth(1)
                .and_then(|code| code.parse::<u16>().ok());
            match status {
                Some(400..=405 | 409 | 422 | 429) if is_draft => bail!(Rejected(
                    "GitLab a refusé l’opération sur le brouillon. Vérifie les droits du compte et la version de la MR."
                )),
                Some(204) if is_draft && sent.is_ok() && result.status.success() => {
                    return Ok(Value::Null);
                }
                _ if is_draft && !matches!(status, Some(200..=299)) => {
                    bail!("Opération non confirmée. Vérifie les brouillons de la MR dans GitLab.");
                }
                Some(409) => bail!(Rejected(
                    "GitLab a refusé la décision. Actualise la MR pour vérifier sa version."
                )),
                Some(400..=404 | 422) => bail!(Rejected(
                    "GitLab a refusé la décision. Vérifie tes permissions et les règles de la MR."
                )),
                Some(200..=299) => {}
                _ => bail!("Décision non confirmée. Vérifie la MR dans GitLab."),
            }
            body = response
                .split_once("\r\n\r\n")
                .or_else(|| response.split_once("\n\n"))
                .context("Réponse GitLab illisible")?
                .1
                .as_bytes();
        }
        let value = serde_json::from_slice::<Value>(body);
        // glab exits nonzero on GraphQL errors even when the HTTP response is 200.
        if endpoint == "graphql"
            && let Ok(value) = &value
        {
            let failed = |value: &Value| value.as_array().is_some_and(|errors| !errors.is_empty());
            if failed(&value["data"]["mergeRequestRequestChanges"]["errors"])
                || (value.get("data").is_none() && failed(&value["errors"]))
            {
                bail!(Rejected(
                    "GitLab a refusé la demande de modifications. Vérifie tes droits et la prise en charge par cette instance."
                ));
            }
            ensure!(
                !failed(&value["errors"]),
                "Décision non confirmée. Vérifie la MR dans GitLab."
            );
        }
        ensure!(
            sent.is_ok() && result.status.success(),
            "Opération non confirmée. Vérifie la MR dans GitLab."
        );
        value.context("Réponse GitLab illisible")
    }

    fn check_support(&self) -> Result<()> {
        let query = r#"query ZedReviewAvailability {
            __type(name: "MergeRequestRequestChangesInput") { name }
        }"#;
        let response = self.post("graphql", &json!({"query":query}), true, || Ok(()))?;
        ensure!(
            response["data"]["__type"]["name"] == "MergeRequestRequestChangesInput",
            "Cette instance GitLab ne propose pas la demande de modifications."
        );
        Ok(())
    }

    fn change_requester(&self) -> Result<String> {
        let query = "query ZedReviewer { currentUser { id } }";
        let response = self.post("graphql", &json!({"query":query}), true, || Ok(()))?;
        response["data"]["currentUser"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .context("Impossible de vérifier l’identité du relecteur GitLab.")
    }

    fn preflight(
        &self,
        base: &str,
        head: &str,
        drafts: &[Draft],
        decision: Decision,
    ) -> Result<Vec<u8>> {
        let diffs = if drafts
            .iter()
            .any(|d| matches!(d.target, Some(Target::Inline { .. })))
        {
            self.diffs()?
        } else {
            Vec::new()
        };
        let refs = self.refs(base, head)?;
        for draft in drafts {
            let target = draft.target.as_ref().context("Ancre ou fil introuvable.")?;
            self.comment(target, &draft.body, &diffs, &refs, false)
                .with_context(|| format!("Vérifie le commentaire « {} ».", draft.title))?;
        }
        if decision != Decision::Comment {
            let approvals: Value =
                serde_json::from_slice(&self.get(&format!("{}/approvals", self.endpoint), false)?)?;
            ensure!(
                approvals["user_can_approve"] == true,
                "Ton compte GitLab ne peut pas approuver cette MR."
            );
            if decision == Decision::Approve {
                ensure!(
                    approvals["user_has_approved"] != true,
                    "Tu as déjà approuvé cette MR."
                );
            } else {
                self.check_support()?;
            }
        }
        Ok(diffs)
    }

    fn decide(
        &self,
        base: &str,
        head: &str,
        decision: Decision,
        before_post: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        match decision {
            Decision::Comment => {}
            Decision::Approve => {
                self.refs(base, head)?;
                let response = self.post(
                    &format!("{}/approve", self.endpoint),
                    &json!({"sha":head}),
                    true,
                    before_post,
                )?;
                // 'approved' describes the MR as a whole, not this reviewer's vote.
                ensure!(
                    response["user_has_approved"] == true
                        && (response["iid"].is_null() || response["iid"] == self.iid),
                    "Approbation non confirmée. Vérifie la MR dans GitLab."
                );
            }
            Decision::RequestChanges => {
                let user = self.change_requester()?;
                let query = r#"mutation ZedRequestChanges($projectPath: ID!, $iid: String!) {
                    mergeRequestRequestChanges(input: {projectPath: $projectPath, iid: $iid}) {
                        errors
                        mergeRequest { iid changeRequesters(first: 100) { nodes { id } } }
                    }
                }"#;
                let iid = self.iid.to_string();
                let payload =
                    json!({"query":query, "variables":{"projectPath":self.project, "iid":iid}});
                // GitLab's mutation has no SHA parameter. Check again immediately before posting.
                self.refs(base, head)?;
                let response = self.post("graphql", &payload, true, before_post)?;
                let result = &response["data"]["mergeRequestRequestChanges"];
                let mr = &result["mergeRequest"];
                ensure!(
                    result["errors"] == json!([])
                        && mr["iid"] == iid
                        && mr["changeRequesters"]["nodes"]
                            .as_array()
                            .is_some_and(|nodes| nodes.iter().any(|node| node["id"] == user)),
                    "Demande de modifications non confirmée. Vérifie la MR dans GitLab."
                );
            }
        }
        Ok(())
    }
}

pub(super) fn preflight(
    url: &str,
    base: &str,
    head: &str,
    drafts: &[Draft],
    decision: Decision,
) -> Result<Vec<u8>> {
    let url = Url::parse(url).context("URL GitLab invalide")?;
    MergeRequest::new(Path::new("glab"), &url)?.preflight(base, head, drafts, decision)
}

pub(super) fn decide(
    url: &str,
    base: &str,
    head: &str,
    decision: Decision,
    before_post: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let url = Url::parse(url).context("URL GitLab invalide")?;
    MergeRequest::new(Path::new("glab"), &url)?.decide(base, head, decision, before_post)
}

// Offsets are relative to the posted line. When they span the whole draft,
// choosing another addition from GitLab's diff would replace different code.
fn suggestion_anchor(body: &str, start: u32, end: u32) -> Result<Option<u32>> {
    let mut required = None;
    for (_, info) in formatting::suggestions(body) {
        let Some(offsets) = info.trim().strip_prefix("suggestion:") else {
            continue;
        };
        let (above, below) = offsets.split_once('+').unwrap_or((offsets, "0"));
        let above = if above.is_empty() {
            "0"
        } else {
            above.strip_prefix('-').unwrap_or("")
        };
        let (Ok(above), Ok(below)) = (above.parse::<u32>(), below.parse::<u32>()) else {
            continue;
        };
        ensure!(
            above <= MAX_OFFSET && below <= MAX_OFFSET,
            "Une suggestion GitLab est limitée à 100 lignes de chaque côté de l’ancre."
        );
        if above + below == end - start {
            let line = start + above;
            ensure!(
                required.is_none_or(|other| other == line),
                "Ces suggestions demandent des ancres différentes."
            );
            required = Some(line);
        }
    }
    Ok(required)
}

fn position(
    diffs: &[u8],
    path: &str,
    start: u32,
    end: u32,
    body: &str,
    include_range: bool,
) -> Result<Value> {
    let required = suggestion_anchor(body, start, end)?;
    // Older versions of glab print one JSON array per page.
    for page in serde_json::Deserializer::from_slice(diffs).into_iter::<Vec<Value>>() {
        for file in page.context("Diff GitLab illisible")? {
            if file["new_path"] != path || file["deleted_file"] == true {
                continue;
            }
            let old_path = file["old_path"]
                .as_str()
                .context("Ancien chemin GitLab absent")?;
            let diff = file["diff"].as_str().context("Diff GitLab indisponible")?;
            let (new, old) = if let Some(line) = required {
                anchor(diff, line, line).context(
                    "La ligne de la suggestion est absente du diff GitLab. Vérifie l’ancre.",
                )?
            } else {
                anchor(diff, start, end)
                    .context("Aucune ligne de cette plage dans le diff GitLab. Vérifie l’ancre.")?
            };
            let mut position = json!({
                "position_type": "text", "new_path": path, "old_path": old_path, "new_line": new
            });
            if let Some(old) = old {
                position["old_line"] = json!(old);
            }
            if include_range
                && start < end
                && let (Some(first), Some(last)) =
                    (diff_line(diff, start, start), diff_line(diff, end, end))
                && first.hunk == last.hunk
            {
                use sha1::{Digest, Sha1};
                let hash = format!("{:x}", Sha1::digest(path.as_bytes()));
                position["line_range"] = json!({
                    "start": first.endpoint(&hash), "end": last.endpoint(&hash)
                });
                // GitLab's range marker belongs on the last line. An explicit
                // suggestion offset, however, must retain its replacement anchor.
                if required.is_none() {
                    position["new_line"] = json!(last.new);
                    if last.added {
                        if let Some(fields) = position.as_object_mut() {
                            fields.remove("old_line");
                        }
                    } else {
                        position["old_line"] = json!(last.old);
                    }
                }
            }
            return Ok(position);
        }
    }
    bail!("Fichier absent du diff GitLab. Vérifie l’ancre.")
}

struct DiffLine {
    hunk: usize,
    old: u32,
    new: u32,
    added: bool,
}

impl DiffLine {
    fn endpoint(&self, hash: &str) -> Value {
        // The legacy line code includes both diff counters even though
        // additions have no corresponding old_line.
        json!({
            "line_code": format!("{hash}_{}_{}", self.old, self.new),
            "type": self.added.then_some("new"),
            "old_line": (!self.added).then_some(self.old),
            "new_line": self.new,
        })
    }
}

fn anchor(diff: &str, start: u32, end: u32) -> Option<(u32, Option<u32>)> {
    let line = diff_line(diff, start, end)?;
    Some((line.new, (!line.added).then_some(line.old)))
}

fn diff_line(diff: &str, start: u32, end: u32) -> Option<DiffLine> {
    let mut counters = None;
    let mut context = None;
    for (index, line) in diff.lines().enumerate() {
        if let Some(header) = line.strip_prefix("@@ -") {
            let (old, new) = header.split_once(" +")?;
            let number = |range: &str| range.split(',').next()?.parse::<u32>().ok();
            counters = Some((index, number(old)?, number(new.split_once(" @@")?.0)?));
            continue;
        }
        let Some((hunk, old, new)) = &mut counters else {
            continue;
        };
        let in_range = (start..=end).contains(new);
        match line.as_bytes().first()? {
            b'+' if in_range => {
                return Some(DiffLine {
                    hunk: *hunk,
                    new: *new,
                    old: *old,
                    added: true,
                });
            }
            b'+' => *new = new.checked_add(1)?,
            b'-' => *old = old.checked_add(1)?,
            b' ' => {
                if in_range && context.is_none() {
                    context = Some(DiffLine {
                        hunk: *hunk,
                        new: *new,
                        old: *old,
                        added: false,
                    });
                }
                *new = new.checked_add(1)?;
                *old = old.checked_add(1)?;
            }
            b'\\' => {} // No newline at end of file
            _ => return None,
        }
    }
    context
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn suggestions_quote_the_snapshot_around_the_first_changed_line() {
        let code = "const invoices = [];\n\nexport function createInvoice(invoice) {\n    save(invoice);\n    notify(invoice.authorEmail);\n";
        let diff = "@@ -3 +3,3 @@\n export function createInvoice(invoice) {\n+    save(invoice);\n+    notify(invoice.authorEmail);\n";
        assert_eq!(
            suggestion_block(code, diff, 3, 4).as_deref(),
            Some(
                "```suggestion:-1+0\nexport function createInvoice(invoice) {\n    save(invoice);\n```"
            )
        );
        assert_eq!(
            suggestion_block(code, diff, 5, 5).as_deref(),
            Some("```suggestion:-0+0\n    notify(invoice.authorEmail);\n```")
        );
        assert_eq!(
            suggestion_block("```\r\n\té \r\n", "", 1, 2).as_deref(),
            Some("````suggestion:-0+1\n```\n\té \n````")
        );
        assert!(suggestion_block(code, diff, 4, 6).is_none());
    }

    #[test]
    fn suggestions_fit_one_hundred_lines_on_each_side() {
        let source = "x\n".repeat(202);
        let diff = "@@ -0,0 +1 @@\n+x\n";
        let block = suggestion_block(&source, diff, 1, 201).unwrap();
        assert!(block.starts_with("```suggestion:-100+100\n"));
        assert!(suggestion_block(&source, diff, 1, 202).is_none());
    }

    #[test]
    fn draft_ranges_use_both_diff_counters_and_keep_suggestion_offsets() -> Result<()> {
        let diff = "@@ -2,1 +3,2 @@\n+added\n context";
        let page = json!([{"old_path":"old","new_path":"new","diff":diff}]).to_string();
        let at = |body| position(page.as_bytes(), "new", 3, 4, body, true);
        let ordinary = at("Comment")?;
        assert_eq!(ordinary["new_line"], 4);
        assert_eq!(ordinary["old_line"], 2);
        assert_eq!(
            ordinary["line_range"],
            json!({
                "start": {
                    "line_code":"c2a6b03f190dfb2b4aa91f8af8d477a9bc3401dc_2_3",
                    "type":"new", "old_line":null, "new_line":3
                },
                "end": {
                    "line_code":"c2a6b03f190dfb2b4aa91f8af8d477a9bc3401dc_2_4",
                    "type":null, "old_line":2, "new_line":4
                }
            })
        );
        let suggestion = at("~~~suggestion:-0+1\nreplacement\n~~~")?;
        assert_eq!(suggestion["new_line"], 3);
        assert!(suggestion.get("old_line").is_none());
        assert_eq!(ordinary["line_range"], suggestion["line_range"]);
        Ok(())
    }

    #[test]
    fn posting_a_suggestion_never_silently_moves_the_replacement() -> Result<()> {
        let body = "Préambule\n\n```suggestion:-1+0\nreplacement\n```";
        let at = |diff: &str, body: &str| {
            let page = json!([{"old_path":"old","new_path":"new","diff":diff}]);
            position(page.to_string().as_bytes(), "new", 3, 4, body, false)
        };
        let diff = "@@ -2 +3,2 @@\n+added\n context";
        let pos = at(diff, body)?;
        assert_eq!(pos["new_line"], 4);
        assert_eq!(pos["old_line"], 2);
        assert!(at("@@ -2,0 +3 @@\n+added", body).is_err());
        assert_eq!(
            at(diff, "````md\n```suggestion:-1+0\n```\n````")?["new_line"],
            3
        );
        assert!(at(diff, &format!("{body}\n\n```suggestion:-0+1\nx\n```")).is_err());
        assert!(at(diff, "```suggestion:-101+0\nx\n```").is_err());
        Ok(())
    }

    #[test]
    fn inline_uses_the_first_addition_in_range_or_the_exact_context_coordinates() -> Result<()> {
        let diff = "@@ -10,3 +11,4 @@ function\n first\n-gone\n+one\n+two\n last\n@@ -30 +34 @@\n-old\n\\ No newline at end of file\n+new\n";
        let pages = format!(
            "[]\n{}",
            json!([{"old_path":"old","new_path":"new","diff":diff}])
        );
        let at = |path, from, to| position(pages.as_bytes(), path, from, to, "", false);
        assert_eq!(
            at("new", 11, 14)?,
            json!({
                "new_path":"new","old_path":"old","position_type":"text","new_line":12
            })
        );
        assert_eq!(
            at("new", 14, 14)?,
            json!({
                "new_path":"new","old_path":"old","position_type":"text","new_line":14,"old_line":12
            })
        );
        assert_eq!(at("new", 14, 34)?["new_line"], 34);
        assert!(at("new", 20, 30).is_err());
        assert!(at("old", 11, 14).is_err());
        assert_eq!(anchor("@@ -0,0 +1 @@\n+new", 1, 1), Some((1, None)));
        assert_eq!(anchor("@@ -1 +0,0 @@\n-deleted", 1, 1), None);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn decisions_check_permissions_refs_and_the_current_reviewers_vote() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let glab = dir.path().join("glab");
        let metadata = dir.path().join("mr");
        let approval = dir.path().join("approval");
        let query = dir.path().join("query");
        let response = dir.path().join("response");
        let sent = dir.path().join("sent");
        let url = Url::parse("https://git.example/group/sub/repo/-/merge_requests/8")?;
        let mr = MergeRequest::new(&glab, &url)?;
        fs::write(
            &glab,
            r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
mr=projects/group%2Fsub%2Frepo/merge_requests/8
test "$GITLAB_HOST" = git.example
for endpoint in "$@"; do :; done
case "$endpoint" in
    "$mr") cat "$dir/mr"; exit ;;
    "$mr/approvals") cat "$dir/approval"; exit ;;
    "$mr/diffs?per_page=100") echo '[]'; exit ;;
    graphql)
        body=$(cat)
        case "$body" in
            *"query ZedReviewAvailability"* | *"query ZedReviewer"*) cat "$dir/query"; exit ;;
            *"mutation ZedRequestChanges"*) ;;
            *) exit 2 ;;
        esac ;;
    "$mr/approve") body=$(cat) ;;
    *) exit 2 ;;
esac
test -f "$dir/ready"
printf '%s' "$body" > "$dir/sent"
cat "$dir/response"
"#,
        )?;
        fs::set_permissions(&glab, fs::Permissions::from_mode(0o700))?;
        let info = json!({
            "web_url": url.as_str(), "iid": 8, "state": "opened", "sha": "bb",
            "diff_refs": {"base_sha":"aa", "head_sha":"bb", "start_sha":"cc"}
        });
        fs::write(&metadata, info.to_string())?;
        let send = |decision| {
            mr.decide("aa", "bb", decision, || {
                fs::write(dir.path().join("ready"), "")?;
                Ok(())
            })
        };
        mr.decide("aa", "bb", Decision::Comment, || panic!("unexpected POST"))?;
        let draft = Draft {
            target: Some(Target::Inline {
                path: "absent.rs".into(),
                start: 1,
                end: 1,
            }),
            ..Default::default()
        };
        assert!(
            mr.preflight("aa", "bb", &[draft], Decision::Comment)
                .is_err()
        );
        fs::write(&approval, r#"{"user_can_approve":false}"#)?;
        assert!(mr.preflight("aa", "bb", &[], Decision::Approve).is_err());
        fs::write(
            &approval,
            r#"{"user_can_approve":true,"user_has_approved":false}"#,
        )?;
        mr.preflight("aa", "bb", &[], Decision::Approve)?;
        fs::write(&query, r#"{"data":{"__type":null}}"#)?;
        assert!(
            mr.preflight("aa", "bb", &[], Decision::RequestChanges)
                .is_err()
        );
        fs::write(
            &query,
            r#"{"data":{"__type":{"name":"MergeRequestRequestChangesInput"},"currentUser":{"id":"user1"}}}"#,
        )?;
        mr.preflight("aa", "bb", &[], Decision::RequestChanges)?;
        let mut stale = info.clone();
        stale["sha"] = json!("cc");
        fs::write(&metadata, stale.to_string())?;
        for decision in [Decision::Approve, Decision::RequestChanges] {
            assert!(
                mr.decide("aa", "bb", decision, || panic!("stale POST"))
                    .is_err()
            );
        }
        assert!(!sent.exists());
        fs::write(&metadata, info.to_string())?;
        fs::write(
            &response,
            "HTTP/2.0 409 Conflict\nContent-Type: application/json\r\n\r\n{}",
        )?;
        assert!(rejected(&send(Decision::Approve).unwrap_err()));
        fs::write(&response, r#"{"approved":true,"user_has_approved":false}"#)?;
        assert!(!rejected(&send(Decision::Approve).unwrap_err()));
        fs::write(
            &response,
            "HTTP/2.0 201 Created\nContent-Type: application/json\r\n\r\n{\"approved\":false,\"user_has_approved\":true}",
        )?;
        send(Decision::Approve)?;
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&sent)?)?,
            json!({"sha":"bb"})
        );
        fs::write(
            &response,
            r#"{"data":{"mergeRequestRequestChanges":{"errors":["denied"]}}}"#,
        )?;
        assert!(rejected(&send(Decision::RequestChanges).unwrap_err()));
        let vote = |user: &str| {
            json!({"data":{"mergeRequestRequestChanges":{"errors":[],"mergeRequest":{
                "iid":"8","changeRequesters":{"nodes":[{"id":user}]}
            }}}})
        };
        fs::write(&response, vote("someone-else").to_string())?;
        assert!(!rejected(&send(Decision::RequestChanges).unwrap_err()));
        fs::write(&response, vote("user1").to_string())?;
        send(Decision::RequestChanges)?;
        let request = serde_json::from_slice::<Value>(&fs::read(&sent)?)?;
        assert_eq!(
            request["variables"],
            json!({"iid":"8", "projectPath":"group/sub/repo"})
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn edits_address_only_the_authors_published_note() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let glab = root.join("glab");
        let thread = root.join("thread");
        let sent = root.join("sent");
        let url = Url::parse("https://git.example/group/sub/repo/-/merge_requests/8")?;
        let mr = MergeRequest::new(&glab, &url)?;
        fs::write(
            &glab,
            r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
mr=projects/group%2Fsub%2Frepo/merge_requests/8
test "$GITLAB_HOST" = git.example
for endpoint in "$@"; do :; done
case "$endpoint" in
    "$mr") cat "$dir/mr" ;;
    user) echo '{"id":7}' ;;
    "$mr/discussions/abcdef") cat "$dir/thread" ;;
    "$mr/discussions/abcdef/notes/"*)
        test "$4" = --method
        test "$5" = PUT
        test -f "$dir/ready"
        echo "$endpoint" > "$dir/endpoint"
        cat > "$dir/sent"
        cat "$dir/response" ;;
    *) exit 2 ;;
esac
"#,
        )?;
        fs::set_permissions(&glab, fs::Permissions::from_mode(0o700))?;
        let metadata = json!({
            "web_url": url.as_str(), "iid": 8, "state": "opened", "sha": "bb",
            "diff_refs": {"base_sha":"aa", "head_sha":"bb", "start_sha":"cc"}
        });
        fs::write(root.join("mr"), metadata.to_string())?;
        let note =
            |id, user, body: &str| json!({"id":id,"author":{"id":user},"body":body,"system":false});
        let answer = |id| fs::write(root.join("response"), note(id, 7, "corrigé").to_string());
        let write_notes =
            |notes: &[Value]| fs::write(&thread, json!({"id":"abcdef","notes":notes}).to_string());
        let edit = NoteEdit {
            target: &Target::Inline {
                path: "client.js".into(),
                start: 3,
                end: 4,
            },
            receipt: "abcdef",
            note_id: Some(11),
            previous: "premier",
            body: "corrigé",
        };
        let mut original = note(11, 7, edit.previous);
        original["position"] = json!({
            "new_path":"client.js", "new_line":4, "base_sha":"aa", "head_sha":"bb",
            "start_sha":"cc", "old_path": "client.js", "line_range":null
        });
        write_notes(&[original.clone(), note(12, 7, "réponse")])?;
        let refused = |edit: &NoteEdit<'_>| {
            mr.update("aa", "bb", edit, || panic!("unexpected PUT"))
                .is_err()
        };
        assert!(refused(&NoteEdit {
            receipt: "../wrong",
            ..edit
        }));
        assert!(refused(&NoteEdit {
            note_id: Some(17),
            ..edit
        }));
        assert!(refused(&NoteEdit {
            body: "```suggestion:-0+1\nx\n```",
            ..edit
        }));
        assert!(refused(&NoteEdit {
            target: &Target::General,
            ..edit
        }));
        assert!(
            mr.update("aa", "dd", &edit, || panic!("stale PUT"))
                .is_err()
        );
        let mut foreign = original.clone();
        foreign["author"]["id"] = json!(9);
        write_notes(&[foreign])?;
        assert!(refused(&edit));
        write_notes(std::slice::from_ref(&original))?;
        assert!(mr.update("aa", "bb", &edit, || bail!("cancelled")).is_err());
        assert!(!sent.exists());
        let update = |edit: &NoteEdit<'_>| {
            mr.update("aa", "bb", edit, || {
                fs::write(root.join("ready"), "")?;
                Ok(())
            })
        };
        let check = |id| -> Result<()> {
            assert_eq!(
                fs::read_to_string(root.join("endpoint"))?.trim(),
                format!("{}/discussions/abcdef/notes/{id}", mr.endpoint)
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(&sent)?)?,
                json!({"body":"corrigé"})
            );
            fs::remove_file(&sent)?;
            Ok(())
        };
        answer(11)?;
        update(&edit)?;
        check(11)?;
        original["body"] = json!("corrigé");
        write_notes(&[original])?;
        mr.update("aa", "bb", &edit, || {
            panic!("retry after lost PUT response")
        })?;
        assert!(!sent.exists());
        // An older receipt only stored the discussion id. Match the first
        // note of that thread, never the first note with matching text.
        let general = NoteEdit {
            target: &Target::General,
            note_id: None,
            ..edit
        };
        write_notes(&[note(12, 7, "réponse")])?;
        assert!(refused(&general));
        write_notes(&[note(11, 7, "premier"), note(12, 7, "réponse")])?;
        update(&general)?;
        check(11)?;
        let reply = NoteEdit {
            target: &Target::Reply {
                discussion: "abcdef".into(),
            },
            receipt: "12",
            previous: "réponse",
            ..general
        };
        assert!(refused(&NoteEdit {
            receipt: "13",
            ..reply
        }));
        assert!(update(&reply).is_err()); // Response belongs to note 11.
        check(12)?;
        answer(12)?;
        update(&reply)?;
        check(12)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn publication_checks_identity_and_refs_before_marking_or_sending() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let glab = dir.path().join("glab");
        let mr = dir.path().join("mr");
        let sent = dir.path().join("sent");
        let url = Url::parse("https://git.example:8443/org/sub/repo/-/merge_requests/8")?;
        let metadata = json!({
            "web_url": url.as_str(), "iid": 8, "state": "opened", "sha": "bb",
            "diff_refs": {"base_sha":"aa", "head_sha":"bb", "start_sha":"cc"}
        });
        fs::write(
            &glab,
            r#"#!/bin/sh
set -eu
test "$PWD" = /
test "$GITLAB_HOST" = git.example:8443
dir=$(dirname "$0")
mr=projects/org%2Fsub%2Frepo/merge_requests/8
case "$*" in
    *"POST "*)
        test "$6" = --input
        test "$7" = -
        test -f "$dir/ready"
        for endpoint in "$@"; do :; done
        if test -f "$dir/diffs"; then
            test "$endpoint" = "$mr/discussions"
            response='{"id":"ab1234","notes":[{"id":413}]}'
        else
            test "$endpoint" = "$mr/discussions/abcdef/notes"
            response='{"id":412}'
        fi
        cat > "$dir/sent"
        echo "$response" ;;
    *"$mr/diffs?per_page=100") cat "$dir/diffs" ;;
    *"$mr") cat "$dir/mr" ;;
    *) exit 1 ;;
esac
"#,
        )?;
        fs::set_permissions(&glab, fs::Permissions::from_mode(0o700))?;
        let client = MergeRequest::new(&glab, &url)?;
        let reply = Target::Reply {
            discussion: "abcdef".into(),
        };
        let body = "Texte\n@fichier `test` \"é\"";
        let publish =
            |ready: fn() -> Result<()>| client.publish("aa", "bb", &reply, body, None, ready);
        for (pointer, replacement) in [
            ("/state", "merged"),
            ("/web_url", "https://other.example"),
            ("/diff_refs/base_sha", "dd"),
            ("/diff_refs/head_sha", "ee"),
            ("/sha", "ff"),
        ] {
            let mut changed = metadata.clone();
            *changed.pointer_mut(pointer).unwrap() = json!(replacement);
            fs::write(&mr, changed.to_string())?;
            assert!(publish(|| panic!("before_post on stale review")).is_err());
        }
        fs::write(&mr, metadata.to_string())?;
        assert!(publish(|| bail!("already sent")).is_err());
        assert!(!sent.exists());
        let id = client.publish("aa", "bb", &reply, body, None, || {
            fs::write(dir.path().join("ready"), "")?;
            Ok(())
        })?;
        assert_eq!(id, ("412".into(), Some(412)));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&sent)?)?,
            json!({"body":body})
        );

        let inline = Target::Inline {
            path: "client.js".into(),
            start: 3,
            end: 4,
        };
        let body = "Texte\n\n```suggestion:-1+0\n    change();\n```";
        let diffs = |diff: &str| {
            fs::write(
                dir.path().join("diffs"),
                json!([{"old_path":"client.js", "new_path":"client.js", "diff":diff}]).to_string(),
            )
        };
        diffs("@@ -2,0 +3 @@\n+added")?;
        assert!(
            client
                .publish("aa", "bb", &inline, body, None, || panic!(
                    "before_post on missing anchor"
                ))
                .is_err()
        );
        diffs("@@ -2,0 +3,2 @@\n+added\n+anchor")?;
        let draft = Draft {
            target: Some(inline.clone()),
            body: body.to_owned(),
            ..Default::default()
        };
        let prepared = client.preflight("aa", "bb", &[draft], Decision::Comment)?;
        diffs("An unexpected second fetch cannot resolve the anchor")?;
        let ids = client.publish("aa", "bb", &inline, body, Some(&prepared), || Ok(()))?;
        assert_eq!(ids, ("ab1234".into(), Some(413)));
        let payload = serde_json::from_slice::<Value>(&fs::read(sent)?)?;
        assert_eq!(payload["body"], body);
        assert_eq!(payload["position"]["new_line"], 4);
        Ok(())
    }
}
