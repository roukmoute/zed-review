//! Display-only views. The draft's original Markdown remains the only input
//! to editing, saving and publication.
use super::{Draft, Review, Target, appearance, formatting};
use eframe::egui::Color32;
use pulldown_cmark::{Event, Options, Parser, Tag};
use serde::{Deserialize, Serialize};
use std::ops::Range;
pub(super) struct Change<'a> {
    pub range: Range<usize>,
    pub before: Option<&'a str>,
    pub after: &'a str,
}

// A bare suggestion applies to just the discussion line. Never compare a
// different range to the revision quoted by the editor's suggestion button.
fn split_block(block: &str) -> Option<(&str, &str)> {
    let (header, block) = block.trim_end().split_once('\n')?;
    let header = header.trim();
    let info = header.trim_start_matches(['`', '~']);
    let fence = &header[..header.len() - info.len()];
    if fence.len() < 3 {
        return None;
    }
    let code = block.strip_suffix(fence)?;
    if !code.is_empty() && !code.ends_with('\n') {
        return None;
    }
    let tag = match info.trim() {
        "suggestion" | "suggestion:-0" => "suggestion:-0+0",
        other => other,
    };
    Some((
        tag,
        code.strip_suffix('\n')
            .unwrap_or(code)
            .trim_end_matches('\r'),
    ))
}

pub(super) fn changes<'a>(body: &'a str, template: Option<&'a str>) -> Vec<Change<'a>> {
    let original = template.and_then(split_block);
    formatting::suggestions(body)
        .filter_map(|(range, _)| {
            let (tag, after) = split_block(&body[range.clone()])?;
            let before = original
                .filter(|(expected, _)| *expected == tag)
                .map(|(_, code)| code);
            Some(Change {
                range,
                before,
                after,
            })
        })
        .collect()
}

#[derive(Clone)]
pub(super) struct Card {
    pub markdown: String,
}

// Keep the saved location independent of the checkbox the user is changing.
#[derive(Serialize, Deserialize)]
pub(super) struct DraftBadge {
    pub label: String,
    pub synced: bool,
    #[serde(default)]
    pub linked: bool,
    #[serde(default)]
    pub general: bool,
}

impl DraftBadge {
    pub fn linked_to_review(review: &Review, draft: &Draft) -> bool {
        review.has_private_note(draft) && !review.link.missing_drafts.contains(&draft.id)
    }

    pub fn for_review(review: &Review, draft: &Draft) -> Self {
        Self {
            label: draft.status(&review.link).into(),
            synced: review.remote_draft(draft),
            linked: Self::linked_to_review(review, draft),
            general: matches!(draft.target, Some(Target::General)),
        }
    }

    pub fn color(&self) -> Color32 {
        if self.synced {
            appearance::BLUE
        } else {
            appearance::AMBER
        }
    }
}

impl Draft {
    // The LSP gets many refresh requests per mouse movement. Read the
    // immutable Git snapshot once, only for drafts with suggestions.
    pub(super) fn card(&self, review: &Review) -> &Card {
        self.card.get_or_init(|| {
            let template = formatting::suggestions(&self.body)
                .next()
                .and_then(|_| review.suggestion(self));
            let status = self.status(&review.link);
            let icon = if self.published.is_some() && !self.modified() {
                "🟢"
            } else if review.remote_draft(self) {
                "🔵"
            } else if self.target.is_some() || self.modified() {
                "🟡"
            } else {
                "⚪"
            };
            let mut md = format!("{icon}  **{status}**   ·   {}", escaped(&self.title));
            if let Some(loc) = &self.location {
                let lines = if loc.start == loc.end {
                    format!("L{}", loc.end)
                } else {
                    format!("L{}–{}", loc.start, loc.end)
                };
                md.push_str(&format!("   ·   `{lines}`"));
            }
            let mut cursor = 0;
            for change in changes(&self.body, template.as_deref()) {
                prose(&mut md, &self.body[cursor..change.range.start]);
                let mut diff = String::new();
                if let Some(before) = change.before {
                    code_rows(&mut diff, before, false);
                }
                code_rows(&mut diff, change.after, true);
                let fence = formatting::backticks(&diff, 3);
                md.push_str(&format!("\n\n{fence}diff\n{diff}{fence}"));
                cursor = change.range.end;
            }
            prose(&mut md, &self.body[cursor..]);
            Card { markdown: md }
        })
    }
}

fn code_rows(diff: &mut String, code: &str, added: bool) {
    for line in code.split('\n') {
        diff.push(if added { '+' } else { '-' });
        diff.push_str(line);
        diff.push('\n');
    }
}

fn escaped(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        if "\\*`_[]<>#~".contains(c) {
            result.push('\\');
        }
        result.push(c);
    }
    result
}

// Escape supplied links, images and raw HTML in the editor surface.
fn prose(md: &mut String, source: &str) {
    let source = source.trim_matches(['\r', '\n']);
    if source.is_empty() {
        return;
    }
    let mut link_end = 0;
    md.push_str("\n\n");
    for (event, range) in Parser::new_ext(
        source,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
    .into_offset_iter()
    {
        if range.start >= link_end
            && matches!(
                event,
                Event::Start(Tag::Link { .. } | Tag::Image { .. })
                    | Event::Html(_)
                    | Event::InlineHtml(_)
            )
        {
            md.push_str(&source[link_end..range.start]);
            md.push_str(&escaped(&source[range.clone()]));
            link_end = range.end;
        }
    }
    md.push_str(&source[link_end..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_compare_matching_code_ranges() {
        let template = "```suggestion:-0+0\n  before();\n```";
        let body =
            "Texte 🐝\n\n````suggestion\n  after(```);\n````\n\n~~~suggestion:-2+0\nother();\n~~~";
        let result = changes(body, Some(template));
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].before, Some("  before();"));
        assert_eq!(result[0].after, "  after(```);");
        assert_eq!(result[1].before, None);
        assert_eq!(result[1].after, "other();");
        assert!(body[result[1].range.clone()].starts_with("~~~suggestion"));
        assert_eq!(changes(body, None)[0].before, None);
        assert!(changes("```suggestion\nincomplete();", None).is_empty());
        assert!(changes("````markdown\n```suggestion\ncode\n```\n````", None).is_empty());
    }

    #[test]
    fn tooltip_does_not_embed_external_media_or_commands() {
        let source = "![image](https://example.test/1) [action](command:foo) <img src='http://example.test'/>";
        let mut md = String::new();
        prose(&mut md, source);
        assert!(!Parser::new(&md).any(|event| matches!(
            event,
            Event::Start(Tag::Image { .. } | Tag::Link { .. })
                | Event::InlineHtml(_)
                | Event::Html(_)
        )));
    }
}
