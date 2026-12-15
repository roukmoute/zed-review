//! Private review notes are scoped to one GitLab account and one merge request.
//! Never substitute a public discussion or publish all of the account's drafts.
use super::{MergeRequest, suggestion_anchor};
use crate::{Draft, Target};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DraftNote {
    pub id: u64,
    pub author_id: u64,
    /// Last confirmed text. The local editor may already have diverged.
    pub body: String,
}

struct Drafts<'a> {
    mr: MergeRequest<'a>,
    mr_id: u64,
    author_id: u64,
    refs: Value,
}

fn same_text(left: &str, right: &str) -> bool {
    left == right || left.trim_end().replace('\r', "") == right.trim_end().replace('\r', "")
}

fn target_of(draft: &Draft) -> Result<&Target> {
    draft.target.as_ref().context("Ancre ou fil introuvable.")
}

fn matches_position(target: &Target, position: &Value, refs: &Value) -> bool {
    match target {
        Target::Reply { .. } => true, // Replies are identified by their thread.
        Target::General => {
            position.is_null()
                || (position.is_object()
                    && ["old_path", "new_path", "old_line", "new_line", "head_sha"]
                        .iter()
                        .all(|key| position[*key].is_null()))
        }
        Target::Inline { path, start, end } => {
            let range = &position["line_range"];
            position["new_path"] == *path
                && position["head_sha"] == refs["head_sha"]
                && position["base_sha"] == refs["base_sha"]
                && position["new_line"]
                    .as_u64()
                    .is_some_and(|line| (u64::from(*start)..=u64::from(*end)).contains(&line))
                && (range.is_null()
                    || (range["start"]["new_line"] == *start && range["end"]["new_line"] == *end))
        }
    }
}

impl<'a> Drafts<'a> {
    fn new(url: &'a Url, base: &str, head: &str) -> Result<Self> {
        let mr = MergeRequest::new(Path::new("glab"), url)?;
        let user: Value = serde_json::from_slice(&mr.get("user", false)?)?;
        let author_id = user["id"]
            .as_u64()
            .filter(|id| *id != 0)
            .context("Compte GitLab introuvable.")?;
        let mut metadata = mr.snapshot()?;
        let refs = MergeRequest::checked_refs(&mut metadata, base, head)?;
        Ok(Self {
            mr,
            mr_id: metadata["id"]
                .as_u64()
                .filter(|id| *id != 0)
                .context("Identifiant de MR GitLab introuvable.")?,
            author_id,
            refs,
        })
    }

    fn check_account(&self, expected: u64) -> Result<()> {
        ensure!(
            self.author_id == expected,
            "Ce brouillon appartient à un autre compte GitLab. Vérifie le compte connecté à glab."
        );
        Ok(())
    }

    fn list(&self, resource: &str) -> Result<Vec<Value>> {
        let bytes = self.mr.get(
            &format!("{}/{resource}?per_page=100", self.mr.endpoint),
            true,
        )?;
        // glab may emit one JSON array per page.
        let mut values = Vec::new();
        let mut pages = serde_json::Deserializer::from_slice(&bytes).into_iter::<Vec<Value>>();
        values.extend(pages.next().context("Réponse GitLab vide.")??);
        for page in pages {
            values.extend(page?);
        }
        Ok(values)
    }

    fn parse(&self, value: &Value, target: &Target) -> Option<DraftNote> {
        let id = value["id"].as_u64().filter(|id| *id > 0)?;
        let body = value["note"].as_str()?;
        let thread_matches = match target {
            Target::Reply { discussion } => value["discussion_id"] == *discussion,
            _ => value["discussion_id"].is_null(),
        };
        if !thread_matches
            || value["author_id"] != self.author_id
            || value["merge_request_id"] != self.mr_id
            || !value["commit_id"].is_null()
            || value["resolve_discussion"] == true
            || !matches_position(target, &value["position"], &self.refs)
        {
            return None;
        }
        Some(DraftNote {
            id,
            author_id: self.author_id,
            body: body.to_owned(),
        })
    }

    fn find(&self, draft: &Draft) -> Result<Option<DraftNote>> {
        let target = target_of(draft)?;
        let mut result = None;
        for value in self.list("draft_notes")? {
            if let Some(mut note) = self.parse(&value, target)
                && same_text(&draft.body, &note.body)
            {
                ensure!(
                    result.is_none(),
                    "Plusieurs brouillons GitLab correspondent à ce commentaire. Vérifie la MR."
                );
                note.body.clone_from(&draft.body);
                result = Some(note);
            }
        }
        Ok(result)
    }

    fn read(&self, target: &Target, previous: &DraftNote) -> Result<(DraftNote, Value)> {
        self.check_account(previous.author_id)?;
        let endpoint = format!("{}/draft_notes/{}", self.mr.endpoint, previous.id);
        let mut value: Value = serde_json::from_slice(&self.mr.get(&endpoint, false)?)?;
        // The API serves an object, but the documented response also shows
        // a single-element array. Never choose between multiple candidates.
        if let Some(items) = value.as_array_mut() {
            ensure!(items.len() == 1, "Réponse GitLab ambiguë.");
            value = items[0].take();
        }
        let note = self
            .parse(&value, target)
            .filter(|note| note.id == previous.id)
            .context("Le brouillon ou son emplacement a changé sur GitLab. Actualise la MR.")?;
        Ok((note, value["position"].take()))
    }
}

pub(crate) fn list_drafts(
    url: &str,
    base: &str,
    head: &str,
    drafts: &[(&Draft, &DraftNote)],
) -> Result<BTreeMap<u64, DraftNote>> {
    if drafts.is_empty() {
        return Ok(BTreeMap::new());
    }
    let url = Url::parse(url)?;
    let session = Drafts::new(&url, base, head)?;
    let mut notes = BTreeMap::new();
    for value in session.list("draft_notes")? {
        let id = value["id"]
            .as_u64()
            .context("Identifiant de brouillon GitLab absent.")?;
        ensure!(notes.insert(id, value).is_none(), "Réponse GitLab ambiguë.");
    }
    let mut linked = BTreeMap::new();
    for (draft, previous) in drafts {
        session.check_account(previous.author_id)?;
        if let Some(value) = notes.get(&previous.id) {
            let mut note = session
                .parse(value, target_of(draft)?)
                .context("L’emplacement d’un brouillon a changé sur GitLab. Vérifie la MR.")?;
            if same_text(&note.body, &previous.body) {
                note.body.clone_from(&previous.body);
            }
            linked.insert(note.id, note);
        }
    }
    Ok(linked)
}

pub(crate) fn find_draft(
    url: &str,
    base: &str,
    head: &str,
    draft: &Draft,
    author_id: u64,
) -> Result<Option<DraftNote>> {
    let url = Url::parse(url)?;
    let session = Drafts::new(&url, base, head)?;
    session.check_account(author_id)?;
    session.find(draft)
}

pub(crate) fn save_draft(
    url: &str,
    base: &str,
    head: &str,
    draft: &Draft,
    previous: Option<&DraftNote>,
    before_send: impl FnOnce(u64) -> Result<()>,
) -> Result<DraftNote> {
    let url = Url::parse(url)?;
    let session = Drafts::new(&url, base, head)?;
    let target = target_of(draft)?;
    let endpoint = format!("{}/draft_notes", session.mr.endpoint);
    let (method, endpoint) = if let Some(previous) = previous {
        let (mut current, _) = session.read(target, previous)?;
        // A PUT may already have succeeded despite a lost response.
        if same_text(&current.body, &draft.body) {
            current.body.clone_from(&draft.body);
            return Ok(current);
        }
        ensure!(
            same_text(&current.body, &previous.body),
            "Ce brouillon a été modifié dans GitLab. Actualise la MR avant de le remplacer."
        );
        ("PUT", format!("{endpoint}/{}", previous.id))
    } else {
        ensure!(
            session.find(draft)?.is_none(),
            "Un brouillon identique existe déjà dans cette MR. Vérifie tes brouillons GitLab."
        );
        ("POST", endpoint)
    };
    let diffs = if matches!(target, Target::Inline { .. }) {
        session.mr.diffs()?
    } else {
        Vec::new()
    };
    let refs = session.mr.refs(base, head)?;
    let (_, mut comment) = session
        .mr
        .comment(target, &draft.body, &diffs, &refs, true)?;
    let mut payload = json!({"note": draft.body});
    if let Target::Reply { discussion } = target
        && previous.is_none()
    {
        payload["in_reply_to_discussion_id"] = json!(discussion);
    }
    if let Some(position) = comment.get_mut("position") {
        payload["position"] = position.take();
    }
    let response = session.mr.send(method, &endpoint, &payload, true, || {
        before_send(session.author_id)
    })?;
    let mut note = session
        .parse(&response, target)
        .filter(|note| {
            previous.is_none_or(|old| old.id == note.id) && same_text(&note.body, &draft.body)
        })
        .context("Enregistrement non confirmé. Vérifie les brouillons de la MR dans GitLab.")?;
    note.body.clone_from(&draft.body);
    Ok(note)
}

pub(crate) fn delete_draft(
    url: &str,
    base: &str,
    head: &str,
    draft: &Draft,
    previous: &DraftNote,
    before_send: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let url = Url::parse(url)?;
    let session = Drafts::new(&url, base, head)?;
    let (current, _) = session.read(target_of(draft)?, previous)?;
    ensure!(
        same_text(&current.body, &previous.body),
        "Ce brouillon a été modifié dans GitLab. Actualise la MR avant de le retirer."
    );
    session.mr.refs(base, head)?;
    let endpoint = format!("{}/draft_notes/{}", session.mr.endpoint, previous.id);
    session
        .mr
        .send("DELETE", &endpoint, &json!({}), true, before_send)?;
    Ok(())
}

pub(crate) fn publish_draft(
    url: &str,
    base: &str,
    head: &str,
    draft: &Draft,
    previous: &DraftNote,
    before_send: impl FnOnce() -> Result<()>,
) -> Result<(String, Option<u64>)> {
    let url = Url::parse(url)?;
    let session = Drafts::new(&url, base, head)?;
    let target = target_of(draft)?;
    session.check_account(previous.author_id)?;
    // The individual publish endpoint returns 204 with no public note ID.
    // Exclude every preexisting note, even an identical older comment.
    let mut before = BTreeSet::new();
    for discussion in session.list("discussions")? {
        for note in discussion["notes"]
            .as_array()
            .context("Fil GitLab illisible.")?
        {
            before.insert(
                note["id"]
                    .as_u64()
                    .context("Identifiant de note GitLab absent.")?,
            );
        }
    }
    let (current, position) = session.read(target, previous)?;
    ensure!(
        same_text(&current.body, &previous.body) && same_text(&draft.body, &current.body),
        "Les versions locale et GitLab du brouillon diffèrent. Actualise la MR avant de publier."
    );
    if let Target::Inline { start, end, .. } = target {
        ensure!(
            suggestion_anchor(&draft.body, *start, *end)?
                .is_none_or(|line| position["new_line"] == line),
            "L’ancre de la suggestion a changé dans GitLab. Vérifie la MR."
        );
    }
    session.mr.refs(base, head)?;
    let endpoint = format!(
        "{}/draft_notes/{}/publish",
        session.mr.endpoint, previous.id
    );
    session
        .mr
        .send("PUT", &endpoint, &json!({}), true, before_send)?;
    let discussions = session.list("discussions").context(
        "Publication confirmée, mais impossible de relire la note sur GitLab. Vérifie la MR.",
    )?;
    receipt(&discussions, &before, target, &current, &session.refs)
}

fn receipt(
    discussions: &[Value],
    before: &BTreeSet<u64>,
    target: &Target,
    draft: &DraftNote,
    refs: &Value,
) -> Result<(String, Option<u64>)> {
    let mut result = None;
    for thread in discussions {
        let Some(id) = thread["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        let Some(notes) = thread["notes"].as_array() else {
            continue;
        };
        for (index, note) in notes.iter().enumerate() {
            let Some(note_id) = note["id"]
                .as_u64()
                .filter(|id| *id > 0 && !before.contains(id))
            else {
                continue;
            };
            if note["system"] == true
                || note["author"]["id"] != draft.author_id
                || !note["body"]
                    .as_str()
                    .is_some_and(|body| same_text(body, &draft.body))
                || !matches_position(target, &note["position"], refs)
            {
                continue;
            }
            let key = match target {
                Target::Reply { discussion } if discussion == id && index > 0 => {
                    note_id.to_string()
                }
                Target::General | Target::Inline { .. } if index == 0 => id.to_owned(),
                _ => continue,
            };
            ensure!(
                result.is_none(),
                "Plusieurs notes publiées correspondent à ce brouillon. Vérifie la MR."
            );
            result = Some((key, Some(note_id)));
        }
    }
    result.context(
        "Publication confirmée, mais impossible d’identifier la note sur GitLab. Vérifie la MR.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_includes_the_account_mr_thread_and_position() -> Result<()> {
        let url = Url::parse("https://gitlab.example/team/app/-/merge_requests/12")?;
        let session = Drafts {
            mr: MergeRequest::new(Path::new("unused"), &url)?,
            mr_id: 87,
            author_id: 14,
            refs: json!({"base_sha":"base", "head_sha":"head"}),
        };
        let mut value = json!({
            "id": 43, "author_id": 14, "merge_request_id": 87, "note": "Hello",
            "discussion_id": null, "position": {"position_type":"text","new_line":null}
        });
        assert!(session.parse(&value, &Target::General).is_some());
        for (field, invalid) in [
            ("id", json!(0)),
            ("author_id", json!(15)),
            ("merge_request_id", json!(12)),
            ("commit_id", json!("abcdef")),
            ("resolve_discussion", json!(true)),
            ("discussion_id", json!("abcd")),
        ] {
            let mut other = value.clone();
            other[field] = invalid;
            assert!(session.parse(&other, &Target::General).is_none());
        }
        let reply = Target::Reply {
            discussion: "abcd".into(),
        };
        assert!(session.parse(&value, &reply).is_none());
        value["discussion_id"] = json!("abcd");
        assert!(session.parse(&value, &reply).is_some());
        value["discussion_id"] = Value::Null;
        value["position"] = json!({
            "base_sha":"base", "head_sha":"head", "new_path":"a.js", "new_line":4,
            "line_range":{"start":{"new_line":2},"end":{"new_line":4}}
        });
        let inline = Target::Inline {
            path: "a.js".into(),
            start: 2,
            end: 4,
        };
        assert!(session.parse(&value, &inline).is_some());
        assert!(session.parse(&value, &Target::General).is_none());
        value["position"]["line_range"]["start"]["new_line"] = json!(1);
        assert!(session.parse(&value, &inline).is_none());
        value["position"]["line_range"] = Value::Null;
        value["position"]["head_sha"] = json!("new-head");
        assert!(session.parse(&value, &inline).is_none());
        Ok(())
    }

    #[test]
    fn receipts_require_a_unique_new_public_note_by_this_account() -> Result<()> {
        let draft = DraftNote {
            id: 11,
            author_id: 7,
            body: "Line 1\r\nLine 2\n".into(),
        };
        let note = |id, author| json!({"id":id, "body":"Line 1\nLine 2", "author":{"id":author}});
        let mut discussions = vec![
            json!({"id":"ab", "notes":[note(1,7),note(2,7)]}),
            json!({"id":"ac", "notes":[note(3,8)]}),
            json!({"id":"ad", "notes":[note(4,7)]}),
        ];
        let before = BTreeSet::from([1]);
        let find = |threads: &[Value], target: Target| {
            receipt(threads, &before, &target, &draft, &Value::Null)
        };
        assert_eq!(
            find(&discussions, Target::General)?,
            ("ad".to_string(), Some(4))
        );
        assert_eq!(
            find(
                &discussions,
                Target::Reply {
                    discussion: "ab".into()
                }
            )?,
            ("2".to_string(), Some(2))
        );
        assert!(find(&discussions[..2], Target::General).is_err());
        discussions.push(json!({"id":"ae", "notes":[note(5,7)]}));
        assert!(find(&discussions, Target::General).is_err());
        Ok(())
    }
}
