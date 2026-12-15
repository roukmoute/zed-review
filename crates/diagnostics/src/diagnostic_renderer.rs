use std::{ops::Range, sync::Arc};

use editor::{
    Anchor, Editor, EditorSnapshot, ToOffset,
    display_map::{BlockContext, BlockPlacement, BlockProperties, BlockStyle},
    hover_popover::diagnostics_markdown_style,
};
use gpui::{AppContext, Entity, Focusable, WeakEntity};
use language::{BufferId, Diagnostic, DiagnosticEntryRef, LanguageRegistry};
use lsp::DiagnosticSeverity;
use markdown::{CopyButtonVisibility, Markdown, MarkdownElement};
use settings::Settings;
use text::Point;
use theme_settings::ThemeSettings;
use ui::{CopyButton, prelude::*};
use util::maybe;

use crate::toolbar_controls::DiagnosticsToolbarEditor;

pub struct DiagnosticRenderer;

impl DiagnosticRenderer {
    pub fn diagnostic_blocks_for_group(
        diagnostic_group: Vec<DiagnosticEntryRef<'_, Point>>,
        buffer_id: BufferId,
        diagnostics_editor: Option<Arc<dyn DiagnosticsToolbarEditor>>,
        language_registry: Option<Arc<LanguageRegistry>>,
        cx: &mut App,
    ) -> Vec<DiagnosticBlock> {
        let Some(primary_ix) = diagnostic_group
            .iter()
            .position(|d| d.diagnostic.is_primary)
        else {
            return Vec::new();
        };
        let primary = &diagnostic_group[primary_ix];
        let group_id = primary.diagnostic.group_id;
        let mut results = vec![];
        for entry in diagnostic_group.iter() {
            let mut markdown = Self::markdown(&entry.diagnostic);
            if entry.diagnostic.is_primary {
                let diagnostic = &primary.diagnostic;
                let review = (diagnostics_editor.is_none()
                    && diagnostic.source.as_deref() == Some("Zed Review"))
                .then(|| ReviewActions::from_diagnostic(diagnostic))
                .flatten();
                if review.is_none() {
                    append_source_and_code(&mut markdown, diagnostic);
                }

                for (ix, entry) in diagnostic_group.iter().enumerate() {
                    if entry.range.start.row.abs_diff(primary.range.start.row) >= 5 {
                        markdown.push_str("\n- hint: [");
                        markdown.push_str(&Markdown::escape(entry.diagnostic.message.as_str()));
                        markdown.push_str(&format!(
                            "](file://#diagnostic-{buffer_id}-{group_id}-{ix})\n",
                        ))
                    }
                }

                results.push(DiagnosticBlock {
                    initial_range: primary.range.clone(),
                    review,
                    severity: primary.diagnostic.severity,
                    diagnostics_editor: diagnostics_editor.clone(),
                    copy_message: primary.diagnostic.message.as_shared_string().clone(),
                    markdown: cx.new(|cx| {
                        Markdown::new(markdown.into(), language_registry.clone(), None, cx)
                    }),
                });
            } else {
                append_source_and_code(&mut markdown, entry.diagnostic);

                markdown.push_str(&format!(
                    " ([back](file://#diagnostic-{buffer_id}-{group_id}-{primary_ix}))"
                ));
                results.push(DiagnosticBlock {
                    initial_range: entry.range.clone(),
                    review: None,
                    severity: entry.diagnostic.severity,
                    diagnostics_editor: diagnostics_editor.clone(),
                    copy_message: entry.diagnostic.message.as_shared_string().clone(),
                    markdown: cx.new(|cx| {
                        Markdown::new(markdown.into(), language_registry.clone(), None, cx)
                    }),
                });
            }
        }

        results
    }

    fn markdown(diagnostic: &Diagnostic) -> String {
        let mut markdown = String::new();

        if let Some(message_markdown) = diagnostic.message.markdown() {
            markdown.push_str(message_markdown);
        } else {
            markdown.push_str(&Markdown::escape(diagnostic.message.as_str()));
        };
        markdown
    }
}

fn append_source_and_code(markdown: &mut String, diagnostic: &Diagnostic) {
    if diagnostic.source.is_none() && diagnostic.code.is_none() {
        return;
    }
    let is_lsp_markdown = diagnostic
        .message
        .lsp_markup()
        .is_some_and(|(kind, _)| kind == &lsp::MarkupKind::Markdown);
    if is_lsp_markdown {
        markdown.push_str("\n\n(");
    } else {
        markdown.push_str(" (");
    }
    if let Some(source) = diagnostic.source.as_ref() {
        markdown.push_str(&Markdown::escape(source));
    }
    if diagnostic.source.is_some() && diagnostic.code.is_some() {
        markdown.push(' ');
    }
    if let Some(code) = diagnostic.code.as_ref() {
        if let Some(description) = diagnostic.code_description.as_ref() {
            markdown.push('[');
            markdown.push_str(&Markdown::escape(&code.to_string()));
            markdown.push_str("](");
            markdown.push_str(&Markdown::escape(description.as_ref()));
            markdown.push(')');
        } else {
            markdown.push_str(&Markdown::escape(&code.to_string()));
        }
    }
    markdown.push(')');
}

impl editor::DiagnosticRenderer for DiagnosticRenderer {
    fn render_group(
        &self,
        diagnostic_group: Vec<DiagnosticEntryRef<'_, Point>>,
        buffer_id: BufferId,
        snapshot: EditorSnapshot,
        editor: WeakEntity<Editor>,
        language_registry: Option<Arc<LanguageRegistry>>,
        cx: &mut App,
    ) -> Vec<BlockProperties<Anchor>> {
        let blocks = Self::diagnostic_blocks_for_group(
            diagnostic_group,
            buffer_id,
            None,
            language_registry,
            cx,
        );

        blocks
            .into_iter()
            .map(|block| {
                let editor = editor.clone();
                BlockProperties {
                    placement: BlockPlacement::Near(
                        snapshot
                            .buffer_snapshot()
                            .anchor_after(block.initial_range.start),
                    ),
                    height: Some(1),
                    style: if block.review.is_some() {
                        BlockStyle::Sticky
                    } else {
                        BlockStyle::Flex
                    },
                    render: Arc::new(move |bcx| {
                        let card = block.render_block(editor.clone(), bcx);
                        if let Some(review) = &block.review {
                            div()
                                .id(("zed-review", review.group_id))
                                .w_full()
                                .pl(bcx.margins.gutter.full_width())
                                .pr(bcx.margins.extended_right)
                                .py_1()
                                .child(card)
                                .into_any_element()
                        } else {
                            card
                        }
                    }),
                    priority: 1,
                }
            })
            .collect()
    }

    fn render_hover(
        &self,
        diagnostic_group: Vec<DiagnosticEntryRef<'_, Point>>,
        range: Range<Point>,
        buffer_id: BufferId,
        language_registry: Option<Arc<LanguageRegistry>>,
        cx: &mut App,
    ) -> Option<Entity<Markdown>> {
        let blocks = Self::diagnostic_blocks_for_group(
            diagnostic_group,
            buffer_id,
            None,
            language_registry,
            cx,
        );
        blocks
            .into_iter()
            .find_map(|block| (block.initial_range == range).then(|| block.markdown))
    }

    fn open_link(
        &self,
        editor: &mut Editor,
        link: SharedString,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        DiagnosticBlock::open_link(editor, &None, link, window, cx);
    }
}

#[derive(Clone)]
struct ReviewActions {
    provider: &'static str,
    remote_draft: bool,
    supports_private: bool,
    group_id: usize,
    arguments: Vec<serde_json::Value>,
    available: bool,
    in_review: bool,
    editable: bool,
    published: bool,
    modified: bool,
}

impl ReviewActions {
    fn from_diagnostic(diagnostic: &Diagnostic) -> Option<Self> {
        let data = diagnostic.data.as_ref()?;
        Some(Self {
            provider: if data["provider"] == "GitHub" {
                "GitHub"
            } else {
                "GitLab"
            },
            remote_draft: data["remoteDraft"] == true,
            supports_private: data["supportsPrivate"] == true,
            group_id: diagnostic.group_id,
            arguments: vec![
                data.get("runId")?.as_str()?.into(),
                data.get("draftId")?.as_str()?.into(),
            ],
            available: data.get("available")?.as_bool()?,
            in_review: data["inReview"] == true,
            editable: data["editable"] == true,
            published: data["published"] == true,
            modified: data["modified"] == true,
        })
    }

    fn buttons(&self, editor: WeakEntity<Editor>) -> impl IntoElement {
        const TOGGLE_PENDING: &str = "zed-review.togglePending";
        let provider = self.provider;
        let action = |command: &'static str, icon, title: SharedString| {
            let editor = editor.clone();
            let mut arguments = self.arguments.clone();
            arguments.push((command == TOGGLE_PENDING && !self.in_review).into());
            IconButton::new((command, self.group_id), icon)
                .icon_size(IconSize::Small)
                .tooltip(ui::Tooltip::text(title))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let Some(editor) = editor.upgrade() else {
                        return;
                    };
                    let editor = editor.read(cx);
                    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
                        return;
                    };
                    let Some(project) = editor.project() else {
                        return;
                    };
                    let project = project.read(cx);
                    let name = lsp::LanguageServerName::new_static("zed-review");
                    let Some(server) =
                        project.language_server_id_for_name(buffer.read(cx), &name, cx)
                    else {
                        return;
                    };
                    project
                        .lsp_store()
                        .update(cx, |store, cx| {
                            store.execute_lsp_command(server, command.into(), arguments.clone(), cx)
                        })
                        .detach_and_log_err(cx);
                })
        };
        h_flex()
            .when(self.editable, |row| {
                row.child(action(
                    "zed-review.edit",
                    IconName::Pencil,
                    if self.published {
                        "Modifier le commentaire publié".into()
                    } else if self.remote_draft {
                        format!("Modifier le brouillon privé sur {provider}").into()
                    } else {
                        "Modifier le brouillon".into()
                    },
                ))
            })
            .when(self.available && !self.in_review, |row| {
                row.child(action(
                    "zed-review.publish",
                    IconName::Send,
                    format!("Publier immédiatement ce commentaire sur {provider}").into(),
                ))
            })
            .when(self.available || self.in_review, |row| {
                row.child(if self.in_review {
                    action(
                        TOGGLE_PENDING,
                        IconName::SquareMinus,
                        if self.remote_draft {
                            format!(
                                "Retirer le brouillon privé de {provider} et le garder en local"
                            )
                            .into()
                        } else {
                            "Retirer de la revue et ne conserver que la copie locale".into()
                        },
                    )
                } else {
                    action(
                        TOGGLE_PENDING,
                        IconName::SquarePlus,
                        if self.supports_private {
                            format!("Ajouter à la revue comme brouillon privé sur {provider}")
                                .into()
                        } else {
                            "Ajouter à la revue en gardant le brouillon en local".into()
                        },
                    )
                })
            })
            .when(self.published && self.modified, |row| {
                row.child(action(
                    "zed-review.update",
                    IconName::Send,
                    format!("Mettre à jour le commentaire sur {provider}").into(),
                ))
            })
    }
}

#[derive(Clone)]
pub(crate) struct DiagnosticBlock {
    review: Option<ReviewActions>,
    pub(crate) initial_range: Range<Point>,
    pub(crate) severity: DiagnosticSeverity,
    pub(crate) markdown: Entity<Markdown>,
    pub(crate) diagnostics_editor: Option<Arc<dyn DiagnosticsToolbarEditor>>,
    pub(crate) copy_message: SharedString,
}

impl DiagnosticBlock {
    pub fn render_block(&self, editor: WeakEntity<Editor>, bcx: &BlockContext) -> AnyElement {
        let cx = &bcx.app;
        let status_colors = cx.theme().status();

        let max_width = bcx.em_width * 120.;

        let (background_color, border_color) = if let Some(review) = &self.review {
            let color = if review.published && !review.modified {
                status_colors.success
            } else if review.remote_draft {
                status_colors.info
            } else {
                status_colors.warning
            };
            (color.opacity(0.12), color)
        } else {
            match self.severity {
                DiagnosticSeverity::ERROR => (status_colors.error_background, status_colors.error),
                DiagnosticSeverity::WARNING => {
                    (status_colors.warning_background, status_colors.warning)
                }
                DiagnosticSeverity::INFORMATION => {
                    (status_colors.info_background, status_colors.info)
                }
                DiagnosticSeverity::HINT => (status_colors.hint_background, status_colors.hint),
                _ => (status_colors.ignored_background, status_colors.ignored),
            }
        };
        let settings = ThemeSettings::get_global(cx);
        let editor_line_height = (settings.line_height() * settings.buffer_font_size(cx)).round();
        let line_height = editor_line_height;
        let diagnostics_editor = self.diagnostics_editor.clone();
        let buttons = self
            .review
            .as_ref()
            .map(|review| review.buttons(editor.clone()).into_any_element());

        let copy_button_id = format!(
            "copy-diagnostic-{}-{}-{}-{}",
            self.initial_range.start.row,
            self.initial_range.start.column,
            self.initial_range.end.row,
            self.initial_range.end.column
        );

        h_flex()
            .max_w(max_width)
            .when(self.review.is_some(), |card| {
                card.w_full().py_1().rounded_sm()
            })
            .pl_1p5()
            .pr_0p5()
            .items_start()
            .gap_1()
            .border_l_2()
            .line_height(line_height)
            .bg(background_color)
            .border_color(border_color)
            .child(
                div().flex_1().min_w_0().child(
                    MarkdownElement::new(
                        self.markdown.clone(),
                        diagnostics_markdown_style(bcx.window, cx),
                    )
                    .code_block_renderer(markdown::CodeBlockRenderer::Default {
                        copy_button_visibility: CopyButtonVisibility::Hidden,
                        wrap_button_visibility: markdown::WrapButtonVisibility::Hidden,
                        border: false,
                    })
                    .on_url_click({
                        move |link, window, cx| {
                            editor
                                .update(cx, |editor, cx| {
                                    Self::open_link(editor, &diagnostics_editor, link, window, cx)
                                })
                                .ok();
                        }
                    }),
                ),
            )
            .children(buttons)
            .child(
                CopyButton::new(copy_button_id, self.copy_message.clone())
                    .tooltip_label("Copy Diagnostic"),
            )
            .into_any_element()
    }

    pub fn open_link(
        editor: &mut Editor,
        diagnostics_editor: &Option<Arc<dyn DiagnosticsToolbarEditor>>,
        link: SharedString,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let Some(diagnostic_link) = link.strip_prefix("file://#diagnostic-") else {
            let workspace = editor.workspace();
            editor::hover_popover::open_markdown_url(workspace, link, window, cx);
            return;
        };
        let Some((buffer_id, group_id, ix)) = maybe!({
            let mut parts = diagnostic_link.split('-');
            let buffer_id: u64 = parts.next()?.parse().ok()?;
            let group_id: usize = parts.next()?.parse().ok()?;
            let ix: usize = parts.next()?.parse().ok()?;
            Some((BufferId::new(buffer_id).ok()?, group_id, ix))
        }) else {
            return;
        };

        if let Some(diagnostics_editor) = diagnostics_editor {
            if let Some(diagnostic) = diagnostics_editor
                .get_diagnostics_for_buffer(buffer_id, cx)
                .into_iter()
                .filter(|d| d.diagnostic.group_id == group_id)
                .nth(ix)
            {
                let multibuffer = editor.buffer().read(cx);
                if let Some(anchor_range) = multibuffer
                    .snapshot(cx)
                    .buffer_anchor_range_to_anchor_range(diagnostic.range)
                {
                    Self::jump_to(editor, anchor_range, window, cx);
                    return;
                }
            }
        } else if let Some(diagnostic) = editor
            .snapshot(window, cx)
            .buffer_snapshot()
            .diagnostic_group(buffer_id, group_id)
            .nth(ix)
        {
            Self::jump_to(editor, diagnostic.range, window, cx)
        };
    }

    fn jump_to<I: ToOffset>(
        editor: &mut Editor,
        range: Range<I>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let snapshot = &editor.buffer().read(cx).snapshot(cx);
        let range = range.start.to_offset(snapshot)..range.end.to_offset(snapshot);

        editor.unfold_ranges(&[range.start..range.end], true, false, cx);
        editor.change_selections(Default::default(), window, cx, |s| {
            s.select_ranges([range.start..range.start]);
        });
        window.focus(&editor.focus_handle(cx), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use language::DiagnosticMessage;
    use pretty_assertions::assert_eq;

    #[test]
    fn test_adapter_markdown_keeps_source_and_code_inline() {
        let diagnostic = Diagnostic {
            message: DiagnosticMessage::plain_with_adapter_markdown(
                "mismatched types\nexpected `usize`, found `char`",
                Some("mismatched types\n\nexpected `usize`, found `char`".into()),
            ),
            source: Some("rust-analyzer".to_string()),
            code: Some(lsp::NumberOrString::String("E0308".to_string())),
            ..Diagnostic::default()
        };

        let mut markdown = DiagnosticRenderer::markdown(&diagnostic);
        append_source_and_code(&mut markdown, &diagnostic);

        assert_eq!(
            markdown,
            "mismatched types\n\nexpected `usize`, found `char` (rust\\-analyzer E0308)"
        );
    }
}
