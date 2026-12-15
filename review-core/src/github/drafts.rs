use super::{PullRequest, Rejected, send, verify_body};
use crate::{Draft, Target};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DraftNote {
    pub id: String,
    pub database_id: u64,
    pub review_id: String,
    pub author_id: u64,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SummaryRef {
    pub id: String,
    pub database_id: u64,
    pub author_id: u64,
    pub body: String,
}

pub(super) struct PendingReview {
    pub id: String,
    pub database_id: u64,
    pub author_id: u64,
    pub body: String,
    // Include unlinked comments and replies. Submitting a review publishes
    // every one of them, including those created on the GitHub website.
    pub comments: BTreeMap<String, Value>,
}

struct Snapshot {
    pull_id: String,
    author_id: u64,
    review: Option<PendingReview>,
}

const PENDING: &str = r#"
query PendingReview($owner: String!, $name: String!, $number: Int!, $cursor: String) {
  viewer { databaseId }
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id number url state baseRefOid headRefOid
      reviews(first: 2, states: [PENDING]) {
        totalCount
        nodes {
          id fullDatabaseId body state viewerDidAuthor commit { oid }
          comments(first: 100, after: $cursor) {
            totalCount pageInfo { hasNextPage endCursor }
            nodes {
              id fullDatabaseId state viewerDidAuthor body path line startLine
              replyTo { id } outdated
            }
          }
        }
      }
    }
  }
}"#;

const START: &str = r#"
mutation StartReview($input: AddPullRequestReviewInput!) {
  addPullRequestReview(input: $input) {
    pullRequestReview { id fullDatabaseId body state viewerDidAuthor commit { oid } }
  }
}"#;

const SUMMARY: &str = r#"
mutation EditReviewBody($input: UpdatePullRequestReviewInput!) {
  updatePullRequestReview(input: $input) {
    pullRequestReview { id fullDatabaseId body state viewerDidAuthor commit { oid } }
  }
}"#;

const ADD: &str = r#"
mutation AddDraft($input: AddPullRequestReviewThreadInput!) {
  addPullRequestReviewThread(input: $input) {
    thread {
      comments(first: 1) {
        nodes {
          id fullDatabaseId state viewerDidAuthor body path line startLine
          replyTo { id } outdated pullRequestReview { id state }
        }
      }
    }
  }
}"#;

const UPDATE: &str = r#"
mutation EditDraft($input: UpdatePullRequestReviewCommentInput!) {
  updatePullRequestReviewComment(input: $input) {
    pullRequestReviewComment {
      id fullDatabaseId state viewerDidAuthor body path line startLine
      replyTo { id } outdated pullRequestReview { id state }
    }
  }
}"#;

const DELETE: &str = r#"
mutation WithdrawDraft($input: DeletePullRequestReviewCommentInput!) {
  deletePullRequestReviewComment(input: $input) {
    pullRequestReview { id state viewerDidAuthor }
    pullRequestReviewComment { id }
  }
}"#;

pub(super) fn graphql_data(bytes: &[u8], success: bool) -> Result<Value> {
    // gh exits nonzero even for HTTP 200 when a GraphQL operation failed.
    // Only classify a refusal as retryable when no mutation result exists.
    let mut result: Value = serde_json::from_slice(bytes).context("Réponse GitHub illisible.")?;
    if let Some(errors) = result.get("errors") {
        let errors = errors.as_array().context("Réponse GitHub illisible.")?;
        if !errors.is_empty() {
            let data = &result["data"];
            let no_result = data.is_null()
                || data
                    .as_object()
                    .is_some_and(|fields| fields.values().all(Value::is_null));
            if no_result
                && errors.iter().all(|error| {
                    matches!(
                        error["type"]
                            .as_str()
                            .or_else(|| error["extensions"]["code"].as_str()),
                        Some(
                            "FORBIDDEN"
                                | "NOT_FOUND"
                                | "UNPROCESSABLE"
                                | "UNPROCESSABLE_ENTITY"
                                | "BAD_USER_INPUT"
                                | "INVALID"
                                | "RATE_LIMITED"
                                | "GRAPHQL_VALIDATION_FAILED"
                        )
                    )
                })
            {
                bail!(Rejected(
                    "GitHub a refusé la demande. Vérifie le compte, les droits et la revue en attente sur cette PR."
                ));
            }
            bail!("Opération non confirmée. Vérifie la revue en attente sur GitHub.");
        }
    }
    ensure!(
        success && result["data"].is_object(),
        "Réponse GitHub incomplète. Vérifie la PR."
    );
    Ok(result["data"].take())
}

fn graphql(query: &str, variables: Value, before: impl FnOnce() -> Result<()>) -> Result<Value> {
    send(
        "POST",
        "graphql",
        &json!({ "query": query, "variables": variables }),
        before,
    )
}

fn id(value: &Value) -> Result<&str> {
    value["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("Identifiant de nœud GitHub absent.")
}

fn database_id(value: &Value) -> Result<u64> {
    let number = &value["fullDatabaseId"];
    number
        .as_u64()
        .or_else(|| number.as_str()?.parse().ok())
        .filter(|id| *id != 0)
        .context("Identifiant numérique GitHub absent.")
}

impl PendingReview {
    fn parse(value: &Value, author_id: u64, head: &str) -> Result<Self> {
        ensure!(
            value["state"] == "PENDING" && value["viewerDidAuthor"] == true,
            "Cette revue GitHub n’est plus en attente ou appartient à un autre compte."
        );
        ensure!(
            value["commit"]["oid"] == head,
            "La revue en attente sur GitHub concerne une autre version de la PR."
        );
        Ok(Self {
            id: id(value)?.to_owned(),
            database_id: database_id(value)?,
            author_id,
            body: value["body"]
                .as_str()
                .context("Message de revue GitHub absent.")?
                .to_owned(),
            comments: BTreeMap::new(),
        })
    }

    fn note(&self, value: &Value, draft: &Draft) -> Result<DraftNote> {
        let Some(Target::Inline { path, start, end }) = &draft.target else {
            bail!("Les lignes de ce commentaire GitHub sont introuvables.");
        };
        ensure!(
            value["viewerDidAuthor"] == true
                && value["state"] == "PENDING"
                && value["replyTo"].is_null()
                && value["outdated"] == false
                && value["path"] == *path
                && value["line"] == *end
                && if start < end {
                    value["startLine"] == *start
                } else {
                    value["startLine"].is_null()
                },
            "Le brouillon GitHub ne correspond plus à ces lignes ou au compte connecté."
        );
        Ok(DraftNote {
            id: id(value)?.to_owned(),
            database_id: database_id(value)?,
            review_id: self.id.clone(),
            author_id: self.author_id,
            body: value["body"]
                .as_str()
                .context("Texte du brouillon GitHub absent.")?
                .to_owned(),
        })
    }

    fn linked(&self, draft: &Draft, previous: &DraftNote) -> Result<DraftNote> {
        let value = self.comments.get(&previous.id).context(
            "Le brouillon est introuvable dans la revue en attente. Vérifie la PR sur GitHub.",
        )?;
        let mut current = self.note(value, draft)?;
        ensure!(
            current.database_id == previous.database_id
                && current.review_id == previous.review_id
                && current.author_id == previous.author_id,
            "Ce brouillon GitHub ne correspond pas à cette revue ou à ce compte."
        );
        if verify_body(value, &previous.body).is_ok() {
            current.body.clone_from(&previous.body);
        } else if verify_body(value, &draft.body).is_ok() {
            current.body.clone_from(&draft.body);
        }
        Ok(current)
    }

    pub(super) fn verify(&self, draft: &Draft, previous: &DraftNote) -> Result<()> {
        let current = self.linked(draft, previous)?;
        ensure!(
            current.body == previous.body && current.body == draft.body,
            "Ce brouillon a changé sur GitHub. Actualise la PR avant de publier."
        );
        Ok(())
    }

    fn find(&self, draft: &Draft) -> Result<Option<DraftNote>> {
        let mut found = None;
        for value in self.comments.values() {
            if verify_body(value, &draft.body).is_ok()
                && let Ok(mut note) = self.note(value, draft)
            {
                ensure!(
                    found.is_none(),
                    "Plusieurs brouillons GitHub correspondent à ce commentaire."
                );
                note.body.clone_from(&draft.body);
                found = Some(note);
            }
        }
        Ok(found)
    }
}

fn snapshot(pull: &PullRequest) -> Result<Snapshot> {
    let (owner, name) = pull
        .remote
        .project
        .split_once('/')
        .context("Dépôt GitHub invalide.")?;
    let mut variables =
        json!({"owner":owner, "name":name, "number":pull.remote.number, "cursor":null});
    let mut cursors = BTreeSet::new();
    let mut snapshot: Option<Snapshot> = None;
    let mut expected_count = None;
    loop {
        let data = graphql(PENDING, variables.clone(), || Ok(()))?;
        let author_id = data["viewer"]["databaseId"]
            .as_u64()
            .filter(|id| *id != 0)
            .context("Compte GitHub introuvable.")?;
        ensure!(
            pull.actor.get().is_none_or(|actor| actor == author_id),
            "Le compte GitHub a changé pendant la revue."
        );
        pull.actor.set(Some(author_id));
        let pr = &data["repository"]["pullRequest"];
        ensure!(
            pr["number"] == pull.remote.number
                && pr["url"]
                    .as_str()
                    .is_some_and(|url| url.eq_ignore_ascii_case(pull.remote.url.as_str()))
                && pr["state"] == "OPEN"
                && pr["baseRefOid"] == pull.base
                && pr["headRefOid"] == pull.head,
            "La PR a changé depuis cette revue. Actualise-la dans Zed Review."
        );
        let pull_id = id(pr)?;
        let reviews = &pr["reviews"];
        let nodes = reviews["nodes"]
            .as_array()
            .context("Revues GitHub illisibles.")?;
        ensure!(
            reviews["totalCount"] == nodes.len() && nodes.len() <= 1,
            "Impossible d’identifier une seule revue GitHub en attente."
        );
        let Some(review) = nodes.first() else {
            ensure!(
                snapshot.is_none(),
                "La revue GitHub a changé pendant sa lecture."
            );
            return Ok(Snapshot {
                pull_id: pull_id.to_owned(),
                author_id,
                review: None,
            });
        };
        let mut current = PendingReview::parse(review, author_id, &pull.head)?;
        let comments = &review["comments"];
        let count = comments["totalCount"]
            .as_u64()
            .context("Nombre de commentaires GitHub absent.")?;
        if let Some(previous) = snapshot.take() {
            let pending = previous.review.context("Revue GitHub absente.")?;
            ensure!(
                previous.pull_id == pull_id
                    && pending.id == current.id
                    && pending.database_id == current.database_id
                    && pending.body == current.body
                    && expected_count == Some(count),
                "La revue GitHub a changé pendant sa lecture."
            );
            current.comments = pending.comments;
        }
        for note in comments["nodes"]
            .as_array()
            .context("Commentaires GitHub illisibles.")?
        {
            ensure!(
                current
                    .comments
                    .insert(id(note)?.to_owned(), note.clone())
                    .is_none(),
                "La liste des commentaires GitHub a changé pendant sa lecture."
            );
        }
        let collected = current.comments.len() as u64;
        let page = &comments["pageInfo"];
        let result = Snapshot {
            pull_id: pull_id.to_owned(),
            author_id,
            review: Some(current),
        };
        if page["hasNextPage"] == false {
            ensure!(
                collected == count,
                "La liste des commentaires GitHub est incomplète."
            );
            return Ok(result);
        }
        let next = page["endCursor"]
            .as_str()
            .filter(|next| !next.is_empty())
            .context("Pagination GitHub incomplète.")?;
        ensure!(
            page["hasNextPage"] == true && collected < count && cursors.insert(next.to_owned()),
            "Pagination GitHub incohérente."
        );
        variables["cursor"] = json!(next);
        expected_count = Some(count);
        snapshot = Some(result);
    }
}

pub(super) fn pending(pull: &PullRequest) -> Result<Option<PendingReview>> {
    Ok(snapshot(pull)?.review)
}

fn review_for_write(pull: &PullRequest, create_if_missing: bool) -> Result<PendingReview> {
    let snapshot = snapshot(pull)?;
    if let Some(review) = snapshot.review {
        return Ok(review);
    }
    ensure!(
        create_if_missing,
        "La revue GitHub n’est plus en attente. Vérifie la PR."
    );
    // Omitting event creates an empty PENDING review. Never send text
    // before a private review ID is known, even on the first draft.
    let data = graphql(
        START,
        json!({"input":{
            "pullRequestId":snapshot.pull_id, "commitOID":pull.head
        }}),
        || Ok(()),
    )?;
    PendingReview::parse(
        &data["addPullRequestReview"]["pullRequestReview"],
        snapshot.author_id,
        &pull.head,
    )
}

impl From<&PendingReview> for SummaryRef {
    fn from(review: &PendingReview) -> Self {
        Self {
            id: review.id.clone(),
            database_id: review.database_id,
            author_id: review.author_id,
            body: review.body.clone(),
        }
    }
}

impl SummaryRef {
    fn same_review(&self, other: &Self) -> bool {
        self.id == other.id
            && self.database_id == other.database_id
            && self.author_id == other.author_id
    }

    fn change(&self, previous: Option<&Self>, body: &str) -> Result<Option<Value>> {
        if let Some(previous) = previous {
            ensure!(
                self.same_review(previous),
                "La revue en attente ou le compte GitHub a changé. Vérifie la PR."
            );
            // A previous update may have succeeded despite a lost response.
            ensure!(
                self.body == previous.body || self.body == body,
                "Le message général a été modifié dans GitHub. Actualise la PR avant de le remplacer."
            );
        } else {
            ensure!(
                self.body.is_empty(),
                "Cette revue contient déjà un message général sur GitHub. Vérifie-le avant de continuer."
            );
        }
        Ok((self.body != body)
            .then(|| json!({"input":{"pullRequestReviewId":self.id,"body":body}})))
    }
}

pub(super) fn write_summary(
    pull: &PullRequest,
    previous: Option<&SummaryRef>,
    body: &str,
    before: impl FnOnce(&SummaryRef) -> Result<()>,
) -> Result<SummaryRef> {
    super::check_suggestions(body, false)?;
    let review = review_for_write(pull, previous.is_none() && !body.is_empty())?;
    let current = SummaryRef::from(&review);
    let Some(variables) = current.change(previous, body)? else {
        return Ok(current);
    };
    let data = graphql(SUMMARY, variables, || before(&current))?;
    let updated = PendingReview::parse(
        &data["updatePullRequestReview"]["pullRequestReview"],
        current.author_id,
        &pull.head,
    )?;
    let confirmed = SummaryRef::from(&updated);
    ensure!(
        current.same_review(&confirmed) && confirmed.body == body,
        "Mise à jour du message général non confirmée. Vérifie la revue en attente sur GitHub."
    );
    Ok(confirmed)
}

pub(crate) fn list_drafts(
    url: &str,
    base: &str,
    head: &str,
    drafts: &[(&Draft, &DraftNote)],
) -> Result<BTreeMap<String, DraftNote>> {
    if drafts.is_empty() {
        return Ok(BTreeMap::new());
    }
    let pull = PullRequest::new(url, base, head)?;
    let snapshot = snapshot(&pull)?;
    let mut linked = BTreeMap::new();
    for (draft, previous) in drafts {
        ensure!(
            snapshot.author_id == previous.author_id,
            "Ce brouillon appartient à un autre compte GitHub."
        );
        if let Some(review) = &snapshot.review
            && review.id == previous.review_id
            && review.comments.contains_key(&previous.id)
        {
            let note = review.linked(draft, previous)?;
            linked.insert(note.id.clone(), note);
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
    let snapshot = snapshot(&PullRequest::new(url, base, head)?)?;
    ensure!(
        snapshot.author_id == author_id,
        "Ce brouillon appartient à un autre compte GitHub."
    );
    match snapshot.review {
        Some(review) => review.find(draft),
        None => Ok(None),
    }
}

fn thread_input(review: &PendingReview, draft: &Draft) -> Result<Value> {
    let Some(Target::Inline { path, start, end }) = &draft.target else {
        bail!("Sélectionne les lignes du diff pour créer un fil GitHub.");
    };
    ensure!(!review.id.is_empty(), "Identifiant de revue GitHub absent.");
    // Supplying only a pull request ID can post a public thread immediately.
    let mut input = json!({
        "pullRequestReviewId":review.id, "body":draft.body, "path":path, "line":end, "side":"RIGHT"
    });
    if start < end {
        input["startLine"] = json!(start);
        input["startSide"] = json!("RIGHT");
    }
    Ok(input)
}

pub(crate) fn save_draft(
    url: &str,
    base: &str,
    head: &str,
    draft: &Draft,
    previous: Option<&DraftNote>,
    before_send: impl FnOnce(u64) -> Result<()>,
) -> Result<DraftNote> {
    ensure!(
        matches!(draft.target, Some(Target::Inline { .. })),
        "Ce commentaire ne correspond pas à un fil du diff GitHub."
    );
    let pull = PullRequest::new(url, base, head)?;
    pull.comment(draft)?;
    let review = review_for_write(&pull, previous.is_none())?;
    let before = || before_send(review.author_id);
    let value = if let Some(previous) = previous {
        let current = review.linked(draft, previous)?;
        if current.body == draft.body {
            return Ok(current);
        }
        ensure!(
            current.body == previous.body,
            "Ce brouillon a été modifié dans GitHub. Actualise la PR avant de le remplacer."
        );
        let data = graphql(
            UPDATE,
            json!({"input":{
                "pullRequestReviewCommentId":previous.id, "body":draft.body
            }}),
            before,
        )?;
        data["updatePullRequestReviewComment"]["pullRequestReviewComment"].clone()
    } else {
        ensure!(
            review.find(draft)?.is_none(),
            "Un brouillon identique existe déjà sur GitHub. Vérifie la revue en attente."
        );
        let data = graphql(ADD, json!({"input":thread_input(&review, draft)?}), before)?;
        data["addPullRequestReviewThread"]["thread"]["comments"]["nodes"][0].clone()
    };
    let mut note = review.note(&value, draft)?;
    ensure!(
        value["pullRequestReview"]["id"] == review.id
            && value["pullRequestReview"]["state"] == "PENDING"
            && previous.is_none_or(|old| old.id == note.id && old.database_id == note.database_id),
        "Enregistrement non confirmé. Vérifie le brouillon dans GitHub."
    );
    verify_body(&value, &draft.body)?;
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
    let pull = PullRequest::new(url, base, head)?;
    let review =
        pending(&pull)?.context("La revue GitHub n’est plus en attente. Vérifie la PR.")?;
    let current = review.linked(draft, previous)?;
    ensure!(
        current.body == previous.body,
        "Ce brouillon a été modifié dans GitHub. Actualise la PR avant de le retirer."
    );
    let data = graphql(DELETE, json!({"input":{"id":current.id}}), before_send)?;
    let response = &data["deletePullRequestReviewComment"];
    let parent = &response["pullRequestReview"];
    ensure!(
        response["pullRequestReviewComment"]["id"] == current.id
            && (parent.is_null()
                || (parent["id"] == review.id
                    && parent["state"] == "PENDING"
                    && parent["viewerDidAuthor"] == true)),
        "Retrait non confirmé. Vérifie les brouillons de la PR dans GitHub."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(start: u32) -> Draft {
        Draft {
            body: "A\nB".into(),
            target: Some(Target::Inline {
                path: "a.rs".into(),
                start,
                end: 4,
            }),
            ..Draft::default()
        }
    }

    fn review() -> Result<PendingReview> {
        let mut review = PendingReview::parse(
            &json!({
                "id":"PRR", "fullDatabaseId":"4500000001", "body":"", "state":"PENDING",
                "viewerDidAuthor":true, "commit":{"oid":"head"}
            }),
            8,
            "head",
        )?;
        review.comments.insert(
            "PRC".to_string(),
            json!({
                "id":"PRC", "fullDatabaseId":"4500000002", "body":"A\r\nB", "state":"PENDING",
                "viewerDidAuthor":true, "path":"a.rs", "line":4, "startLine":3,
                "outdated":false, "replyTo":null
            }),
        );
        Ok(review)
    }

    #[test]
    fn summary_updates_only_the_body_including_when_clearing_it() -> Result<()> {
        let review = review()?;
        let mut current = SummaryRef::from(&review);
        assert_eq!(
            current.change(None, "one\n\ntwo")?,
            Some(json!({"input":{"pullRequestReviewId":"PRR","body":"one\n\ntwo"}}))
        );
        current.body = "one\n\ntwo".into();
        assert_eq!(
            current.change(Some(&current), "")?,
            Some(json!({"input":{"pullRequestReviewId":"PRR","body":""}}))
        );
        Ok(())
    }

    #[test]
    fn summary_never_adopts_an_unlinked_body_or_overwrites_a_remote_edit() -> Result<()> {
        let mut current = SummaryRef::from(&review()?);
        let previous = current.clone();
        current.body = "message from GitHub".into();
        assert!(current.change(None, &current.body).is_err());
        assert!(current.change(None, "").is_err());
        assert!(current.change(Some(&previous), "").is_err());
        assert!(current.change(Some(&previous), "local edit").is_err());
        Ok(())
    }

    #[test]
    fn a_lost_body_update_is_idempotent_only_for_the_same_review_and_account() -> Result<()> {
        let mut current = SummaryRef::from(&review()?);
        let previous = current.clone();
        current.body = "new text".into();
        assert!(current.change(Some(&previous), "new text")?.is_none());
        for other in [
            SummaryRef {
                id: "another".into(),
                ..previous.clone()
            },
            SummaryRef {
                database_id: 1,
                ..previous.clone()
            },
            SummaryRef {
                author_id: 5,
                ..previous.clone()
            },
        ] {
            assert!(current.change(Some(&other), "new text").is_err());
        }
        Ok(())
    }

    #[test]
    fn thread_creation_requires_a_pending_review_and_uses_right_side_lines() -> Result<()> {
        let mut review = review()?;
        assert_eq!(
            thread_input(&review, &draft(3))?,
            json!({
                "pullRequestReviewId":"PRR", "body":"A\nB", "path":"a.rs", "side":"RIGHT",
                "line":4, "startSide":"RIGHT", "startLine":3
            })
        );
        let single = thread_input(&review, &draft(4))?;
        assert!(single.get("startLine").is_none() && single.get("startSide").is_none());
        assert!(
            thread_input(
                &review,
                &Draft {
                    target: Some(Target::General),
                    ..Draft::default()
                }
            )
            .is_err()
        );
        review.id.clear();
        assert!(thread_input(&review, &draft(3)).is_err());
        Ok(())
    }

    #[test]
    fn recovery_needs_exactly_one_match_and_retains_large_rest_ids() -> Result<()> {
        let mut review = review()?;
        let draft = draft(3);
        let previous = review.find(&draft)?.context("missing note")?;
        assert_eq!(
            (review.database_id, previous.database_id),
            (4_500_000_001, 4_500_000_002)
        );
        review.verify(&draft, &previous)?;
        let mut other = review
            .comments
            .get("PRC")
            .context("missing comment")?
            .clone();
        other["id"] = json!("PRC2");
        other["fullDatabaseId"] = json!(4_500_000_003_u64);
        review.comments.insert("PRC2".to_string(), other);
        assert!(review.find(&draft).is_err());
        Ok(())
    }

    #[test]
    fn verification_rejects_external_edits_and_moved_or_published_comments() -> Result<()> {
        let mut review = review()?;
        let draft = draft(3);
        let previous = review.find(&draft)?.context("missing note")?;
        for (field, invalid) in [
            ("body", json!("edited in the browser")),
            ("viewerDidAuthor", json!(false)),
            ("fullDatabaseId", json!(25)),
            ("state", json!("SUBMITTED")),
            ("replyTo", json!({"id":"other"})),
            ("path", json!("b.rs")),
            ("outdated", json!(true)),
            ("startLine", Value::Null),
            ("line", json!(9)),
        ] {
            let note = review.comments.get_mut("PRC").context("missing note")?;
            let original = std::mem::replace(&mut note[field], invalid);
            assert!(review.verify(&draft, &previous).is_err());
            review.comments.get_mut("PRC").context("missing note")?[field] = original;
        }
        review.author_id += 1;
        assert!(review.verify(&draft, &previous).is_err());
        Ok(())
    }

    #[test]
    fn graphql_errors_do_not_turn_a_partial_write_into_a_retry() -> Result<()> {
        let error = |data: Value| {
            let payload = json!({"data":data,"errors":[{"type":"UNPROCESSABLE"}]});
            graphql_data(payload.to_string().as_bytes(), false)
                .err()
                .context("unexpected success")
        };
        assert!(super::super::rejected(&error(
            json!({"addPullRequestReviewThread":null})
        )?));
        assert!(!super::super::rejected(&error(
            json!({"addPullRequestReviewThread":{"thread":null}})
        )?));
        assert!(graphql_data(br#"{"data":{"viewer":{}}}"#, false).is_err());
        Ok(())
    }
}
