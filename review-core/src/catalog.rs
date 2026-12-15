use crate::{
    github, gitlab,
    source::{self, Provider, Remote},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::path::Path;
use url::{Url, form_urlencoded};

pub(crate) const PAGE_SIZE: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Open,
    Merged,
    Closed,
    All,
}

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub url: String,
    pub number: u64,
    pub title: String,
    pub author: String,
    pub project: String,
    pub source: String,
    pub target: String,
    pub labels: Vec<String>,
    pub reviewers: Vec<String>,
    pub updated: String,
    pub draft: bool,
    pub state: State,
    pub comments: Option<u64>,
}

struct Scope {
    provider: Provider,
    url: Url,
}

impl Scope {
    fn parse(input: &str) -> Result<Self> {
        let malformed = "Adresse HTTPS de serveur GitLab, de dépôt ou de revue attendue.";
        let (provider, mut url) = source::remote_address(input.trim(), malformed)?;
        if url.path() != "/" {
            let path = url.path().strip_prefix('/').context(malformed)?;
            let project = if let Ok(remote) = Remote::parse(url.as_str()) {
                remote.project
            } else {
                let path = match provider {
                    Provider::GitLab => path.strip_suffix("/-/merge_requests").unwrap_or(path),
                    Provider::GitHub if path.split('/').count() == 3 => {
                        path.strip_suffix("/pulls").unwrap_or(path)
                    }
                    Provider::GitHub => path,
                };
                path.strip_suffix(".git").unwrap_or(path).to_owned()
            };
            ensure!(source::valid_project(provider, &project), "{malformed}");
            url.set_path(&project);
        }
        Ok(Self { provider, url })
    }

    fn project(&self) -> &str {
        self.url.path().trim_start_matches('/')
    }

    fn get(&self, endpoint: &str, page: u32) -> Result<Value> {
        ensure!(page > 0, "Numéro de page invalide.");
        let endpoint = format!("{endpoint}&per_page={PAGE_SIZE}&page={page}");
        match self.provider {
            Provider::GitHub => github::get(&endpoint),
            Provider::GitLab => serde_json::from_slice(&gitlab::get(
                Path::new("glab"),
                &self.url,
                &endpoint,
                false,
            )?)
            .context("Réponse GitLab illisible."),
        }
    }

    fn reviews(&self, state: State, query: &str) -> Result<String> {
        let project = self.project();
        match self.provider {
            Provider::GitLab => {
                let prefix = if project.is_empty() {
                    String::new()
                } else {
                    format!("projects/{}/", project.replace('/', "%2F"))
                };
                let state = match state {
                    State::Open => "opened",
                    State::Closed => "closed",
                    State::Merged => "merged",
                    State::All => "all",
                };
                let mut endpoint = format!(
                    "{prefix}merge_requests?scope=all&state={state}&order_by=updated_at&sort=desc"
                );
                if !query.trim().is_empty() {
                    endpoint.push_str("&search=");
                    endpoint.extend(form_urlencoded::byte_serialize(query.trim().as_bytes()));
                }
                Ok(endpoint)
            }
            Provider::GitHub => {
                ensure!(
                    !project.is_empty(),
                    "Choisis un dépôt GitHub pour afficher ses PR."
                );
                let state = match state {
                    State::Open => "open",
                    State::Closed | State::Merged => "closed",
                    State::All => "all",
                };
                Ok(format!(
                    "repos/{project}/pulls?state={state}&sort=updated&direction=desc"
                ))
            }
        }
    }

    fn link<'a>(&self, item: &'a Value) -> Result<&'a str> {
        let key = match self.provider {
            Provider::GitHub => "html_url",
            Provider::GitLab => "web_url",
        };
        item[key].as_str().context("Adresse absente de la réponse.")
    }

    fn item(&self, item: &Value) -> Result<Item> {
        let remote = Remote::parse(self.link(item)?)?;
        let github = self.provider == Provider::GitHub;
        let number = if github {
            &item["number"]
        } else {
            &item["iid"]
        };
        ensure!(
            remote.url.origin() == self.url.origin()
                && number == remote.number
                && (self.project().is_empty()
                    || self.project().eq_ignore_ascii_case(&remote.project)),
            "Cette revue ne correspond pas au serveur ou au dépôt demandé."
        );

        let state = match item["state"].as_str() {
            Some("opened" | "open") => State::Open,
            Some("closed") if github && item["merged_at"].is_string() => State::Merged,
            Some("closed") => State::Closed,
            Some("merged") => State::Merged,
            _ => bail!("État de revue inconnu."),
        };
        let author = if github {
            &item["user"]
        } else {
            &item["author"]
        };
        let username = if github { "login" } else { "username" };
        let reviewers = if github {
            "requested_reviewers"
        } else {
            "reviewers"
        };
        let mut people = Vec::new();
        for field in [reviewers, "assignees"] {
            for person in item[field].as_array().into_iter().flatten() {
                if let Some(name) = person[username].as_str()
                    && !people.iter().any(|entry| entry == name)
                {
                    people.push(name.to_owned());
                }
            }
        }
        let labels = item["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|label| label.as_str().or_else(|| label["name"].as_str()))
            .map(str::to_owned)
            .collect();
        let (source, target, comments) = if github {
            (
                &item["head"]["ref"],
                &item["base"]["ref"],
                &item["comments"],
            )
        } else {
            (
                &item["source_branch"],
                &item["target_branch"],
                &item["user_notes_count"],
            )
        };
        Ok(Item {
            url: remote.url.into(),
            number: remote.number,
            project: remote.project,
            title: item["title"]
                .as_str()
                .context("Titre de revue introuvable.")?
                .to_owned(),
            author: author[username]
                .as_str()
                .or_else(|| author["name"].as_str())
                .unwrap_or_default()
                .to_owned(),
            source: source.as_str().unwrap_or_default().to_owned(),
            target: target.as_str().unwrap_or_default().to_owned(),
            updated: item["updated_at"].as_str().unwrap_or_default().to_owned(),
            labels,
            reviewers: people,
            draft: item["draft"] == true || item["work_in_progress"] == true,
            state,
            comments: comments.as_u64(),
        })
    }

    fn repositories(&self, response: &Value) -> Result<(Vec<String>, bool)> {
        let items = response.as_array().context("Liste des dépôts illisible.")?;
        let mut projects = Vec::new();
        for item in items {
            let fork = match self.provider {
                Provider::GitHub => item["fork"] == true,
                // GitLab omits an inaccessible upstream. Only forks expose
                // mr_default_target_self, even when its value is false.
                Provider::GitLab => {
                    item["forked_from_project"].is_object()
                        || item["mr_default_target_self"].is_boolean()
                }
            };
            if fork {
                continue;
            }
            let (_, url) = source::remote_address(self.link(item)?, "Adresse de dépôt invalide.")?;
            ensure!(
                url.origin() == self.url.origin(),
                "Le serveur a renvoyé un dépôt d’une autre instance."
            );
            // Examples such as owner/.github cannot be opened by our checkout
            // parser. Pagination must count the original, unfiltered page.
            if source::valid_project(
                self.provider,
                url.path().strip_prefix('/').unwrap_or_default(),
            ) {
                projects.push(url.into());
            }
        }
        Ok((projects, items.len() == PAGE_SIZE))
    }
}

pub(crate) fn scope(input: &str) -> Result<String> {
    let scope = Scope::parse(input)?;
    Ok(scope.url.as_str().trim_end_matches('/').to_owned())
}

pub(crate) fn list(scope: &str, state: State, page: u32, query: &str) -> Result<Vec<Item>> {
    let scope = Scope::parse(scope)?;
    let reviews = scope.get(&scope.reviews(state, query)?, page)?;
    reviews
        .as_array()
        .context("Liste des revues illisible.")?
        .iter()
        .map(|item| scope.item(item))
        .collect()
}

pub(crate) fn projects(origin: &str, page: u32) -> Result<(Vec<String>, bool)> {
    let scope = Scope::parse(origin)?;
    ensure!(
        scope.project().is_empty(),
        "Indique le serveur sans chemin de dépôt."
    );
    let endpoint = match scope.provider {
        Provider::GitHub => "user/repos?sort=pushed&direction=desc",
        // GitLab's simple representation omits the fork relationship.
        Provider::GitLab => "projects?membership=true&order_by=last_activity_at&sort=desc",
    };
    scope.repositories(&scope.get(endpoint, page)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_scopes_without_accepting_credentials_or_unsafe_paths() -> Result<()> {
        for (input, expected) in [
            ("https://gitlab.example", "https://gitlab.example"),
            (
                "https://gitlab.example:4443/",
                "https://gitlab.example:4443",
            ),
            (
                "https://gitlab.example/team/group/app.git",
                "https://gitlab.example/team/group/app",
            ),
            (
                "https://gitlab.example/team/group/app/-/merge_requests/12?x=y",
                "https://gitlab.example/team/group/app",
            ),
            (
                "https://gitlab.example/team/app/-/merge_requests",
                "https://gitlab.example/team/app",
            ),
            (
                "https://github.com/team/app/pull/42#discussion",
                "https://github.com/team/app",
            ),
            (
                "https://github.com/team/app/pulls",
                "https://github.com/team/app",
            ),
        ] {
            assert_eq!(scope(input)?, expected);
        }
        for input in [
            "http://gitlab.example",
            "https://gitlab.example:0",
            "https://github.com:4443/team/repo",
            "https://gitlab.example//team/repo",
            "https://gitlab.example/team/repo/../other",
            "https://user:token@gitlab.example/team/repo",
            "https://gitlab.example/team/%2Frepo",
            "https://github.com/team/repo/extra",
            "https://gitlab.example/team/repo/-/merge_requests/0",
            "https://gitlab.example/team/--help",
            "/my/local/repo",
        ] {
            assert!(scope(input).is_err(), "{input}");
        }
        Ok(())
    }

    #[test]
    fn gitlab_queries_cover_all_projects_or_one_subgroup_and_escape_search() -> Result<()> {
        let host = Scope::parse("https://gitlab.example")?;
        assert_eq!(
            host.reviews(State::Open, "")?,
            "merge_requests?scope=all&state=opened&order_by=updated_at&sort=desc"
        );
        let project = Scope::parse("https://gitlab.example/team/group/app")?;
        assert_eq!(
            project.reviews(State::All, " été &page=99 ")?,
            "projects/team%2Fgroup%2Fapp/merge_requests?scope=all&state=all&order_by=updated_at&sort=desc&search=%C3%A9t%C3%A9+%26page%3D99"
        );
        let mut row = json!({
            "iid": 12, "state":"opened", "web_url":"https://gitlab.example/team/group/app/-/merge_requests/12",
            "author":{"username":"alice"}, "title":"Test", "draft":true, "source_branch":"fix", "target_branch":"main",
            "labels":["bug"], "reviewers":[{"username":"bob"}], "assignees":[{"username":"bob"},{"username":"cam"}],
            "updated_at":"2026-01-01T10:00:00Z", "user_notes_count": 8
        });
        let item = project.item(&row)?;
        assert_eq!(host.item(&row)?.project, "team/group/app");
        assert_eq!(item.author, "alice");
        assert_eq!(item.reviewers, ["bob", "cam"]);
        assert_eq!(item.comments, Some(8));
        assert!(item.draft);
        assert!(
            Scope::parse("https://gitlab.example/team/other")?
                .item(&row)
                .is_err()
        );
        assert!(
            Scope::parse("https://gitlab.example:4443")?
                .item(&row)
                .is_err()
        );
        row["iid"] = json!(13);
        assert!(project.item(&row).is_err());
        Ok(())
    }

    #[test]
    fn github_distinguishes_closed_from_merged_in_the_same_page() -> Result<()> {
        let project = Scope::parse("https://github.com/team/app")?;
        assert_eq!(
            project.reviews(State::Merged, "")?,
            "repos/team/app/pulls?state=closed&sort=updated&direction=desc"
        );
        assert!(
            Scope::parse("https://github.com")?
                .reviews(State::All, "")
                .is_err()
        );
        let mut row = json!({
            "html_url":"https://github.com/Team/app/pull/42", "number":42, "title":"Test", "state":"closed",
            "user":{"login":"alice"}, "head":{"ref":"fix"}, "base":{"ref":"main"}, "labels":[{"name":"bug"}],
            "requested_reviewers":[{"login":"bob"}], "merged_at":null
        });
        let item = project.item(&row)?;
        assert_eq!(item.state, State::Closed);
        assert_eq!(item.source, "fix");
        assert_eq!(item.target, "main");
        assert_eq!(item.reviewers, ["bob"]);
        assert_eq!(item.labels, ["bug"]);
        assert_eq!(item.comments, None);
        row["merged_at"] = json!("2026-01-01T10:00:00Z");
        assert_eq!(project.item(&row)?.state, State::Merged);
        Ok(())
    }

    #[test]
    fn gitlab_hides_forks_even_when_the_upstream_is_private() -> Result<()> {
        let host = Scope::parse("https://gitlab.example")?;
        let (projects, more) = host.repositories(&json!([
            {"web_url":"https://gitlab.example/alice/app", "forked_from_project":{"id":12}},
            {"web_url":"https://gitlab.example/bob/app", "mr_default_target_self":false},
            {"web_url":"https://gitlab.example/cam/app", "mr_default_target_self":true},
            {"web_url":"https://gitlab.example/team/app", "forked_from_project":null, "forks_count":3}
        ]))?;
        assert_eq!(projects, ["https://gitlab.example/team/app"]);
        assert!(!more);
        let project = Scope::parse("https://gitlab.example/team/app")?;
        let review = project.item(&json!({
            "web_url":"https://gitlab.example/team/app/-/merge_requests/1",
            "iid":1, "state":"opened", "title":"From a fork",
            "source_project_id":23, "target_project_id":12
        }))?;
        assert_eq!(review.project, "team/app");
        Ok(())
    }

    #[test]
    fn github_keeps_paging_through_forks_and_keeps_the_upstream() -> Result<()> {
        let host = Scope::parse("https://github.com")?;
        let fork = json!({"html_url":"https://github.com/alice/app", "fork":true});
        let (projects, more) = host.repositories(&Value::Array(vec![fork.clone(); PAGE_SIZE]))?;
        assert!(projects.is_empty());
        assert!(more);
        let (projects, more) = host.repositories(&json!([
            fork,
            {"html_url":"https://github.com/team/app", "fork":false, "forks_count":42}
        ]))?;
        assert_eq!(projects, ["https://github.com/team/app"]);
        assert!(!more);
        assert_eq!(
            scope("https://github.com/alice/app/pull/42")?,
            "https://github.com/alice/app"
        );
        Ok(())
    }

    #[test]
    fn member_projects_check_origin_and_keep_paging_after_skipping_unsupported_paths() -> Result<()>
    {
        let host = Scope::parse("https://github.com")?;
        let mut page = vec![json!({"html_url":"https://github.com/team/.github"}); PAGE_SIZE - 1];
        page.push(json!({"html_url":"https://github.com/team/client/"}));
        let (projects, more) = host.repositories(&Value::Array(page))?;
        assert_eq!(projects, ["https://github.com/team/client"]);
        assert!(more);
        assert!(
            host.repositories(&json!([{"html_url":"https://other.example/team/client"}]))
                .is_err()
        );
        let host = Scope::parse("https://gitlab.example:4443")?;
        let (projects, more) =
            host.repositories(&json!([{"web_url":"https://gitlab.example:4443/team/group/app"}]))?;
        assert_eq!(projects, ["https://gitlab.example:4443/team/group/app"]);
        assert!(!more);
        Ok(())
    }
}
