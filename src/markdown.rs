use pulldown_cmark::{Event::*, Options, Parser, Tag, TagEnd};
use ratatui::prelude::{Color, Line, Modifier, Span, Style, Text as Doc};

#[test]
fn chinese_report() {
    let d = render(
        "# 审核\n\n**结论：**记录 `code`\n\n- 项目\n\n|指标|值|\n|---|---|\n|请求|2|\n\n```\n**原样**\n```",
    );
    let s = d.to_string();
    assert!(
        s.contains("结论： 记录 code") && s.contains("请求 │ 2") && s.contains("**原样**"),
        "{s}"
    );
    assert!(
        d.lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content.contains("结论") && s.style.add_modifier.contains(Modifier::BOLD))
    );
}

pub fn render(input: &str) -> Doc<'static> {
    let mut doc = Doc::default();
    let mut line = Line::default();
    let mut styles = vec![Style::default()];
    let mut lists = vec![];
    let mut code = false;
    let mut quoted = 0usize;
    let flush = |doc: &mut Doc<'static>, line: &mut Line<'static>| {
        if !line.spans.is_empty() {
            doc.push_line(std::mem::take(line));
        }
    };
    // CommonMark treats Chinese punctuation before closing ** as non-flanking
    // when the next Han character immediately follows it. Separate only prose.
    let mut normalized = String::new();
    let mut fenced = false;
    for raw in input.split_inclusive('\n') {
        if raw.trim_start().starts_with("```") || raw.trim_start().starts_with("~~~") {
            fenced = !fenced;
            normalized.push_str(raw);
            continue;
        }
        if fenced {
            normalized.push_str(raw);
            continue;
        }
        for (i, part) in raw.split('`').enumerate() {
            if i > 0 {
                normalized.push('`');
            }
            if i % 2 == 1 {
                normalized.push_str(part);
                continue;
            }
            for (p, c) in part.char_indices() {
                if c.is_alphanumeric()
                    && ["：**", "。**", "！**", "？**", "）**", "，**"]
                        .iter()
                        .any(|s| part[..p].ends_with(s))
                {
                    normalized.push(' ');
                }
                normalized.push(c);
            }
        }
    }
    for e in Parser::new_ext(
        &normalized,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    ) {
        let style = *styles.last().unwrap();
        match e {
            Start(tag) => {
                let mut next = style;
                match tag {
                    Tag::Heading { .. } => {
                        flush(&mut doc, &mut line);
                        next = style.fg(Color::Cyan).add_modifier(Modifier::BOLD);
                    }
                    Tag::Strong | Tag::TableHead => {
                        next = style.add_modifier(Modifier::BOLD).fg(Color::LightYellow)
                    }
                    Tag::Emphasis => next = style.add_modifier(Modifier::ITALIC),
                    Tag::Strikethrough => next = style.add_modifier(Modifier::CROSSED_OUT),
                    Tag::Link { .. } => {
                        next = style
                            .fg(Color::LightBlue)
                            .add_modifier(Modifier::UNDERLINED)
                    }
                    Tag::BlockQuote(_) => {
                        quoted += 1;
                        next = style.fg(Color::Gray);
                    }
                    Tag::CodeBlock(_) => {
                        flush(&mut doc, &mut line);
                        code = true;
                        next = style.fg(Color::LightGreen);
                    }
                    Tag::List(start) => {
                        flush(&mut doc, &mut line);
                        lists.push(start);
                    }
                    Tag::Item => {
                        flush(&mut doc, &mut line);
                        let pad = "  ".repeat(lists.len().saturating_sub(1).min(12));
                        let bullet = if let Some(Some(n)) = lists.last_mut() {
                            let b = format!("{n}. ");
                            *n = n.saturating_add(1);
                            b
                        } else {
                            "• ".into()
                        };
                        line.push_span(Span::styled(pad + &bullet, style.fg(Color::Cyan)));
                    }
                    Tag::TableCell if !line.spans.is_empty() => {
                        line.push_span(Span::styled(" │ ", style.fg(Color::DarkGray)))
                    }
                    _ => {}
                }
                styles.push(next);
            }
            End(tag) => {
                styles.pop();
                match tag {
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Table => {
                        flush(&mut doc, &mut line);
                        if lists.is_empty() {
                            doc.push_line("");
                        }
                    }
                    TagEnd::List(_) => {
                        lists.pop();
                        flush(&mut doc, &mut line);
                    }
                    TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow => {
                        flush(&mut doc, &mut line)
                    }
                    TagEnd::BlockQuote(_) => quoted = quoted.saturating_sub(1),
                    TagEnd::CodeBlock => {
                        code = false;
                        flush(&mut doc, &mut line);
                    }
                    _ => {}
                }
            }
            Text(s) if code => {
                for l in s.lines() {
                    doc.push_line(Span::styled(format!("  {l}"), style));
                }
            }
            Text(s) | Html(s) | InlineHtml(s) => {
                if quoted > 0 && line.spans.is_empty() {
                    line.push_span("▎ ");
                }
                line.push_span(Span::styled(s.into_string(), style));
            }
            Code(s) => line.push_span(Span::styled(s.into_string(), style.fg(Color::LightGreen))),
            TaskListMarker(b) => line.push_span(if b { "☑ " } else { "☐ " }),
            SoftBreak | HardBreak => flush(&mut doc, &mut line),
            Rule => {
                flush(&mut doc, &mut line);
                doc.push_line("────────────────────────");
            }
            _ => {}
        }
    }
    flush(&mut doc, &mut line);
    doc
}
