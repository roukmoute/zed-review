//! Local Markdown transformations for the draft editor.
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Format {
    Bold,
    Italic,
    Strike,
    Code,
    CodeBlock,
    Link,
    Quote,
    BulletList,
    OrderedList,
    TaskList,
    Table,
    Heading,
    Suggestion,
    Emoji(&'static str),
}

// Helpers work in byte offsets. Only the editor boundary uses character indices.
type Replacement = (String, Range<usize>);

fn wrap(left: &str, body: &str, right: &str) -> Replacement {
    (
        format!("{left}{body}{right}"),
        left.len()..left.len() + body.len(),
    )
}

pub(super) fn backticks(content: &str, minimum: usize) -> String {
    let longest = content.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(minimum.max(longest + 1))
}

fn unmark<'a>(body: &'a str, mark: &str) -> Option<&'a str> {
    body.strip_prefix(mark)?.strip_suffix(mark)
}

// A second click while the formatted text is still selected removes its markers.
fn unwrap_selection(
    text: &str,
    range: &mut Range<usize>,
    left: &str,
    right: &str,
) -> Option<Replacement> {
    if range.start == range.end
        || !text[..range.start].ends_with(left)
        || !text[range.end..].starts_with(right)
    {
        return None;
    }
    let body = &text[range.clone()];
    range.start -= left.len();
    range.end += right.len();
    Some((body.to_owned(), 0..body.len()))
}

fn inline(text: &str, range: &mut Range<usize>, format: Format) -> Replacement {
    let selected = &text[range.clone()];
    if format == Format::Code && selected.contains('\n') {
        return block(text, range, Format::CodeBlock, None);
    }
    let body = selected.trim();
    if body.is_empty() {
        range.start = range.end;
    } else {
        range.start += selected.len() - selected.trim_start().len();
        range.end = range.start + body.len();
    }
    if format == Format::Link {
        if (body.starts_with("https://") || body.starts_with("http://"))
            && !body.contains(char::is_whitespace)
        {
            return wrap("[", "libellé", &format!("]({body})"));
        }
        if body.is_empty() {
            return wrap("[", "libellé", "](https://)");
        }
        return wrap(&format!("[{body}]("), "https://", ")");
    }

    let mark = match format {
        Format::Bold => "**".into(),
        Format::Italic => "_".into(),
        Format::Strike => "~~".into(),
        Format::Code => backticks(body, 1),
        _ => unreachable!(),
    };
    if body.contains('\n') {
        // Emphasis cannot span blank lines. Keep blank lines and indentation intact.
        let remove = body
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .all(|s| unmark(s, &mark).is_some());
        let value = body
            .split('\n')
            .map(|line| {
                let part = line.trim();
                if part.is_empty() {
                    return line.to_owned();
                }
                if remove {
                    line.replacen(part, unmark(part, &mark).unwrap_or(part), 1)
                } else {
                    line.replacen(part, &format!("{mark}{part}{mark}"), 1)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let end = value.len();
        return (value, 0..end);
    }
    if let Some(inner) = unmark(body, &mark).filter(|s| !s.contains(&mark)) {
        return wrap("", inner, "");
    }
    let padding = format == Format::Code && (body.starts_with('`') || body.ends_with('`'));
    let (left, right) = if padding {
        (format!("{mark} "), format!(" {mark}"))
    } else {
        (mark.clone(), mark)
    };
    if let Some(inner) = unwrap_selection(text, range, &left, &right) {
        return inner;
    }
    let placeholder = if format == Format::Code {
        "code"
    } else {
        "texte"
    };
    wrap(
        &left,
        if body.is_empty() { placeholder } else { body },
        &right,
    )
}

fn line_body(line: &str, format: Format) -> (bool, &str) {
    match format {
        Format::Heading => {
            let body = line.trim_start_matches('#');
            if (1..=6).contains(&(line.len() - body.len()))
                && let Some(s) = body.strip_prefix(' ')
            {
                return (true, s);
            }
        }
        Format::Quote => {
            if let Some(body) = line.strip_prefix('>') {
                return (true, body.strip_prefix(' ').unwrap_or(body));
            }
        }
        _ => {
            if let Some(item) = line
                .strip_prefix(['-', '*', '+'])
                .and_then(|s| s.strip_prefix(' '))
            {
                for marker in ["[ ] ", "[x] ", "[X] "] {
                    if let Some(body) = item.strip_prefix(marker) {
                        return (format == Format::TaskList, body);
                    }
                }
                return (format == Format::BulletList, item);
            }
            if let Some((number, body)) = line.split_once(". ")
                && !number.is_empty()
                && number.bytes().all(|c| c.is_ascii_digit())
            {
                return (format == Format::OrderedList, body);
            }
        }
    }
    (false, line)
}

fn lines(text: &str, range: &mut Range<usize>, format: Format) -> Replacement {
    // Selecting through the newline leaves the following line untouched.
    range.start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    range.end += text[range.end..]
        .find('\n')
        .unwrap_or(text.len() - range.end);
    let block = &text[range.clone()];
    let multiline = block.contains('\n');
    let remove = block
        .lines()
        .filter(|s| !s.trim().is_empty())
        .all(|s| line_body(s.trim_start(), format).0);
    let mut result = String::new();
    let mut number = 0;
    let mut focus = 0;
    for (i, line) in block.split('\n').enumerate() {
        if i > 0 {
            result.push('\n');
        }
        let item = line.trim_start();
        result.push_str(&line[..line.len() - item.len()]);
        if item.is_empty() && multiline {
            if format == Format::Quote && !remove {
                result.push('>');
            }
            continue;
        }
        let (marked, body) = line_body(item, format);
        if marked && remove {
            result.push_str(body);
            continue;
        }
        number += 1;
        if marked && format != Format::OrderedList {
            result.push_str(item);
            continue;
        }
        let (marker, placeholder) = match format {
            Format::Heading => ("### ", "Titre"),
            Format::Quote => ("> ", "Citation"),
            Format::BulletList => ("- ", "Élément"),
            Format::OrderedList => {
                result.push_str(&format!("{number}. "));
                ("", "Élément")
            }
            Format::TaskList => ("- [ ] ", "À faire"),
            _ => unreachable!(),
        };
        result.push_str(marker);
        focus = result.len();
        result.push_str(if body.is_empty() { placeholder } else { body });
    }
    let start = if multiline { 0 } else { focus };
    let end = result.len();
    (result, start..end)
}

fn separator(mut side: impl Iterator<Item = char>) -> &'static str {
    match (side.next(), side.next()) {
        (None, _) | (Some('\n'), Some('\n')) => "",
        (Some('\n'), _) => "\n",
        _ => "\n\n",
    }
}

fn block(
    text: &str,
    range: &mut Range<usize>,
    format: Format,
    suggestion: Option<&str>,
) -> Replacement {
    let selected = &text[range.clone()];
    let (content, focus) = match format {
        Format::CodeBlock => {
            let fence = backticks(selected, 3);
            let left = format!("{fence}\n");
            let right = format!("\n{fence}");
            if let Some(inner) = unwrap_selection(text, range, &left, &right) {
                return inner;
            }
            wrap(
                &left,
                if selected.is_empty() {
                    "code"
                } else {
                    selected
                },
                &right,
            )
        }
        Format::Table => {
            let mut rows = String::from(" | Colonne 2 |\n| --- | --- |");
            for line in selected.split('\n') {
                rows.push_str(&format!("\n| {} |   |", line.replace('|', "\\|")));
            }
            wrap("| ", "Colonne 1", &rows)
        }
        Format::Suggestion => {
            // Insert the suggested code after the explanation, preserving any selected prose.
            range.end += text[range.end..]
                .find('\n')
                .unwrap_or(text.len() - range.end);
            range.start = range.end;
            let block = suggestion.unwrap_or_default().trim_end_matches('\n');
            let start = block.find('\n').map_or(0, |i| i + 1);
            let end = block.rfind('\n').unwrap_or(block.len()).max(start);
            (block.to_owned(), start..end)
        }
        _ => unreachable!(),
    };
    let before = separator(text[..range.start].chars().rev());
    let after = separator(text[range.end..].chars());
    (
        format!("{before}{content}{after}"),
        before.len() + focus.start..before.len() + focus.end,
    )
}

pub(super) fn apply(
    text: &mut String,
    selection: Range<usize>,
    format: Format,
    suggestion: Option<&str>,
) -> Range<usize> {
    let byte = |index| {
        text.char_indices()
            .nth(index)
            .map_or(text.len(), |(i, _)| i)
    };
    let mut range =
        byte(selection.start.min(selection.end))..byte(selection.start.max(selection.end));
    if format == Format::Suggestion && suggestion.is_none_or(|s| s.trim().is_empty()) {
        return text[..range.start].chars().count()..text[..range.end].chars().count();
    }
    if !range.is_empty() && text[..range.end].ends_with('\n') {
        range.end -= 1;
    }
    let (replacement, focus) = match format {
        Format::Bold | Format::Italic | Format::Strike | Format::Code | Format::Link => {
            inline(text, &mut range, format)
        }
        Format::CodeBlock | Format::Table | Format::Suggestion => {
            block(text, &mut range, format, suggestion)
        }
        Format::Emoji(symbol) => {
            range.start = range.end;
            (symbol.to_owned(), symbol.len()..symbol.len())
        }
        _ => lines(text, &mut range, format),
    };
    let start = text[..range.start].chars().count() + replacement[..focus.start].chars().count();
    let end = start + replacement[focus].chars().count();
    text.replace_range(range, &replacement);
    start..end
}

pub(super) fn suggestion_block(source: &str, start: u32, end: u32, tag: &str) -> Option<String> {
    let offset = start.checked_sub(1)? as usize;
    let count = end.checked_sub(start)? as usize + 1;
    let lines: Vec<_> = source.lines().skip(offset).take(count).collect();
    if lines.len() != count {
        return None;
    }
    let code = lines.join("\n");
    let fence = backticks(&code, 3);
    Some(format!("{fence}{tag}\n{code}\n{fence}"))
}

// Use the same Markdown parser as the preview. Quoted examples nested inside a
// longer code fence should never select a GitLab discussion line.
pub(super) fn suggestions(
    body: &str,
) -> impl Iterator<Item = (Range<usize>, pulldown_cmark::CowStr<'_>)> {
    use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
    Parser::new(body)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = event
                && (&*info == "suggestion" || info.starts_with("suggestion:"))
            {
                Some((range, info))
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{Format::*, *};

    fn picked(s: &str, selection: Range<usize>) -> String {
        s.chars()
            .skip(selection.start)
            .take(selection.len())
            .collect()
    }

    #[test]
    fn emoji_and_suggestions_preserve_text_and_byte_offsets() {
        let mut s = "Vérifie ceci".to_owned();
        assert_eq!(apply(&mut s, 0..7, Emoji("👍"), None), 8..8);
        assert_eq!(s, "Vérifie👍 ceci");
        let block = "```suggestion:-0+0\n  test();\n```";
        s.push_str(&format!("\n\n{block}\n\nFin."));
        let (range, info) = suggestions(&s).next().unwrap();
        assert_eq!(s[range].trim_end(), block);
        assert_eq!(&*info, "suggestion:-0+0");
    }

    #[test]
    fn inline_marks_toggle_around_unicode_and_leave_spaces_outside() {
        for (format, mark) in [(Bold, "**"), (Italic, "_"), (Strike, "~~"), (Code, "`")] {
            let mut s = "🐝 côté cour".to_owned();
            let inner = apply(&mut s, 1..7, format, None);
            assert_eq!(s, format!("🐝 {mark}côté{mark} cour"));
            assert_eq!(picked(&s, inner.clone()), "côté");
            assert_eq!(apply(&mut s, inner, format, None), 2..6);
            assert_eq!(s, "🐝 côté cour");
        }
        let mut s = "Un\n\n  deuxième\n".to_owned();
        let selection = apply(&mut s, 0..usize::MAX, Bold, None);
        assert_eq!(s, "**Un**\n\n  **deuxième**\n");
        apply(&mut s, selection, Bold, None);
        assert_eq!(s, "Un\n\n  deuxième\n");
    }

    #[test]
    fn cursor_places_a_selected_placeholder() {
        for (format, expected) in [
            (Bold, "texte"),
            (Link, "libellé"),
            (CodeBlock, "code"),
            (Heading, "Titre"),
            (Quote, "Citation"),
            (BulletList, "Élément"),
            (OrderedList, "Élément"),
            (TaskList, "À faire"),
            (Table, "Colonne 1"),
        ] {
            let mut s = "🐝\n".to_owned();
            let selection = apply(&mut s, 2..2, format, None);
            assert_eq!(picked(&s, selection), expected, "{format:?}");
        }
        let mut s = "déjà".to_owned();
        let selection = apply(&mut s, 0..4, Link, None);
        assert_eq!(s, "[déjà](https://)");
        assert_eq!(picked(&s, selection), "https://");
    }

    #[test]
    fn line_formats_switch_lists_and_do_not_touch_next_line() {
        let mut s = "hors\n- un\n- deux\nfin".to_owned();
        let range = apply(&mut s, 8..17, OrderedList, None);
        assert_eq!(s, "hors\n1. un\n2. deux\nfin");
        let range = apply(&mut s, range, TaskList, None);
        assert_eq!(s, "hors\n- [ ] un\n- [ ] deux\nfin");
        let range = apply(&mut s, range, TaskList, None);
        assert_eq!(s, "hors\nun\ndeux\nfin");
        let range = apply(&mut s, range, Quote, None);
        assert_eq!(s, "hors\n> un\n> deux\nfin");
        apply(&mut s, range, Quote, None);
        assert_eq!(s, "hors\nun\ndeux\nfin");
    }

    #[test]
    fn delimiters_leave_user_content_intact() {
        let mut s = "`mot`".to_owned();
        let range = apply(&mut s, 0..5, Code, None);
        assert_eq!(s, "`` `mot` ``");
        apply(&mut s, range, Code, None);
        assert_eq!(s, "`mot`");
        let mut s = "avant\n  ```\naprès".to_owned();
        let range = apply(&mut s, 6..12, CodeBlock, None);
        assert_eq!(s, "avant\n\n````\n  ```\n````\n\naprès");
        assert_eq!(picked(&s, range), "  ```");
        let mut s = "  côté();\n  retour();".to_owned();
        let range = apply(&mut s, 0..usize::MAX, Code, None);
        assert_eq!(s, "```\n  côté();\n  retour();\n```");
        apply(&mut s, range, Code, None);
        assert_eq!(s, "  côté();\n  retour();");
        let mut s = "a|b\nc".to_owned();
        apply(&mut s, 0..5, Table, None);
        assert!(s.ends_with("| a\\|b |   |\n| c |   |"));
    }

    #[test]
    fn suggestion_keeps_the_explanation_and_selects_only_replacement_code() {
        let mut s = "Évite ceci.\nMerci.".to_owned();
        let block = "```suggestion:-0+1\n  déjà();\n  🐝();\n```";
        assert_eq!(apply(&mut s, 0..5, Suggestion, None), 0..5);
        let range = apply(&mut s, 0..5, Suggestion, Some(block));
        assert_eq!(s, format!("Évite ceci.\n\n{block}\n\nMerci."));
        assert_eq!(picked(&s, range), "  déjà();\n  🐝();");
    }
}
