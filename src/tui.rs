use super::*;
use crossterm::{
    event::{self, Event, KeyCode as K, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    prelude::*,
    widgets::{Block, List, ListState, Paragraph, Wrap},
};
use std::{io, sync::mpsc, time::Duration};

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}
#[derive(Copy, Clone, PartialEq)]
enum Page {
    Sessions,
    Reports,
    Models,
}
struct View {
    page: Page,
    files: Vec<PathBuf>,
    items: Vec<String>,
    state: ListState,
    body: String,
    scroll: u16,
    model: String,
}
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
pub fn describe(v: &Value, timeline: bool) -> String {
    let overview = &v["overview"];
    let mut text = format!(
        "{} sessions   ·   {} events\n",
        overview["sessions"].as_array().map_or(0, Vec::len),
        overview["events"]
    );
    if let Some(id) = v["id"].as_str() {
        text += &format!("Saved   {id}\n")
    }
    for s in overview["sessions"].as_array().into_iter().flatten() {
        let rate = match (s["input"].as_u64(), s["cached"].as_u64()) {
            (Some(i), Some(c)) if i > 0 && s["cache_complete"] == true => {
                format!("{:.2}%", 100. * c as f64 / i as f64)
            }
            _ => "unknown".into(),
        };
        text += &format!(
            "\n#{}   {}{}\n{} requests   ·   {} tools   ·   {} errors\n{} in   ·   {} out   ·   {} cache\n",
            s["session"],
            s["status"].as_str().unwrap_or("unknown"),
            if s["torn"] == true {
                "   incomplete tail"
            } else {
                ""
            },
            s["requests"],
            s.get("observed_tools").unwrap_or(&s["tool_calls"]),
            s["errors"],
            s["input"],
            s["output"],
            rate
        );
        if let Some(t) = s.get("trace") {
            text += &format!(
                "编辑错误 {}/{} · 压缩 {} · 遥测 {}/{} 轮\n",
                s["edit_errors"],
                s["tools"]["edit"].as_u64().unwrap_or(0),
                s["compactions"],
                s["measured_turns"],
                s["turns"]
            );
            if t["main"] == 0 {
                text += "无主请求追踪，无法核实缓存覆盖率。\n";
            } else {
                let pct = t["reported_pct"]
                    .as_f64()
                    .map_or("未知".to_string(), |x| format!("{x:.2}%"));
                text += &format!(
                    "主请求缓存 {pct}（有效上报 {}/{}）· 摘要 {} · 重试 {} · P95 {} ms\n可比前缀：稳定 {} / 变化 {}\n",
                    t["reported"],
                    t["main"],
                    t["summaries"],
                    t["retries"],
                    t["p95_ms"],
                    t["stable_prefix"],
                    t["changed_prefix"]
                );
            }
        }
    }
    for (i, a) in v["analysis"].as_array().into_iter().flatten().enumerate() {
        text += &analysis::summary(i + 1, a);
    }
    if let Some(findings) = v["diagnosis"].as_array() {
        text += "\n本地诊断 · 仅反映日志，不代表任务验收\n";
        if findings.is_empty() {
            text += "未命中现有诊断规则。\n";
        }
        for f in findings {
            text += &format!(
                "#{} [{}] {} ×{} refs {}\n{}\n",
                f["session"],
                f["level"].as_str().unwrap_or(""),
                f["code"].as_str().unwrap_or(""),
                f["count"],
                f["refs"],
                f["next"].as_str().unwrap_or("")
            );
        }
    } else {
        text += "\nLocal observations\n";
        if let Some(groups) = overview["groups"].as_array() {
            if groups.is_empty() {
                text += "No recorded anomalies. Task correctness unknown.\n"
            }
            for g in groups {
                text += &format!(
                    "{}   ×{}   refs {}\n",
                    g["symptom"].as_str().unwrap_or("?"),
                    g["observations"],
                    g["refs"]
                )
            }
        }
    }
    if let Some(s) = v["review"]["diagnosis"].as_str() {
        text += &format!("\nModel review  ·  {}\n{}\n", v["review"]["model"], s)
    }
    if let Some(s) = v["review_error"].as_str() {
        text += &format!("\nReview unavailable   {s}")
    }
    if timeline && let Some(rows) = v["timeline"].as_array() {
        text += "\nEvidence\n";
        for r in rows.iter().take(300) {
            text += &format!(
                "#{}  {}  {}{}\n",
                r["ref"],
                r["type"].as_str().unwrap_or("?"),
                r["tool"].as_str().unwrap_or(""),
                if r["error"] == true { "  failed" } else { "" }
            )
        }
        if rows.len() > 300 {
            text += "More events in the saved JSON report.\n"
        }
    }
    clean(&text)
}
impl View {
    fn select(&mut self, app: &App, i: usize) {
        self.scroll = 0;
        self.state.select((!self.items.is_empty()).then_some(i));
        let Some(item) = self.items.get(i) else {
            self.body = "No entries. Press r to refresh sessions.".into();
            return;
        };
        let result = match self.page {
            Page::Sessions => load(&self.files[i..=i]).map(|d| {
                describe(
                    &json!({"overview":d.overview(),"analysis":d.analyses,"diagnosis":diagnosis::findings(&d)}),
                    false,
                )
            }),
            Page::Reports => app.report(item).map(|v| describe(&v, true)),
            Page::Models => Ok(format!(
                "Press Enter to use {} for future reviews.\nYour main agent is unchanged.",
                clean(item)
            )),
        };
        self.body = result.unwrap_or_else(|e| clean(&format!("{e:#}")));
    }
    fn show(&mut self, app: &App, page: Page, models: Vec<String>) -> Result<()> {
        let items = match page {
            Page::Sessions => {
                self.files = journal::list(&app.gap)?;
                self.files
                    .iter()
                    .map(|p| {
                        format!(
                            "{}  · {}",
                            p.file_stem().unwrap_or_default().to_string_lossy(),
                            p.parent()
                                .and_then(Path::file_name)
                                .unwrap_or_default()
                                .to_string_lossy()
                                .chars()
                                .take(11)
                                .collect::<String>()
                        )
                    })
                    .collect()
            }
            Page::Reports => app.reports_list()?,
            Page::Models => models,
        };
        self.items = items;
        self.page = page;
        self.state = ListState::default();
        self.select(app, 0);
        Ok(())
    }
    fn draw(&mut self, f: &mut Frame, busy: Option<&str>) {
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(f.area());
        f.render_widget(
            Paragraph::new(Line::from(vec![
                " GAP DOCTOR  ".cyan().bold(),
                clean(&self.model).gray(),
                busy.unwrap_or("   ·   Local").yellow(),
            ])),
            head,
        );
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
                .areas(body);
        let title = match self.page {
            Page::Sessions => " Sessions ",
            Page::Reports => " Reports ",
            Page::Models => " Models ",
        };
        f.render_stateful_widget(
            List::new(self.items.iter().map(|s| clean(s).replace('\n', " ")))
                .block(Block::bordered().title(title))
                .highlight_style(Style::new().black().on_cyan().bold())
                .highlight_symbol("› "),
            left,
            &mut self.state,
        );
        f.render_widget(
            Paragraph::new(self.body.as_str())
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0))
                .block(Block::bordered().title(" Analysis ")),
            right,
        );
        let line = match self.page {
            Page::Sessions => "Enter save   a send review   c last 5 local   A send last 5",
            Page::Models => "Enter set model",
            Page::Reports => "Read-only saved reports",
        };
        f.render_widget(
            Paragraph::new(format!(
                " {line}\n r sessions   h reports   m models   PgUp/Dn scroll   q quit"
            ))
            .cyan(),
            foot,
        );
    }
}
enum Reply {
    Models(Vec<String>),
    Report(String),
}
pub fn run(app: App) -> Result<()> {
    let mut view = View {
        page: Page::Sessions,
        files: vec![],
        items: vec![],
        state: ListState::default(),
        body: String::new(),
        scroll: 0,
        model: app.route()?.unwrap_or_else(|| "No model".into()),
    };
    view.show(&app, Page::Sessions, vec![])?;
    enable_raw_mode()?;
    let _screen = Screen;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let (tx, rx) = mpsc::channel::<Result<Reply>>();
    let mut busy = None;
    loop {
        if let Ok(reply) = rx.try_recv() {
            busy = None;
            view.scroll = 0;
            match reply {
                Ok(Reply::Models(m)) => view.show(&app, Page::Models, m)?,
                Ok(Reply::Report(s)) => view.body = s,
                Err(e) => view.body = clean(&format!("{e:#}")),
            }
        }
        terminal.draw(|f| view.draw(f, busy))?;
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == K::Char('q')
            || key.code == K::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            break;
        }
        if busy.is_some() {
            continue;
        }
        let i = view.state.selected().unwrap_or(0);
        let res = (|| -> Result<()> {
            match key.code {
                K::Up | K::Char('k') => view.select(&app, i.saturating_sub(1)),
                K::Down | K::Char('j') => {
                    view.select(&app, (i + 1).min(view.items.len().saturating_sub(1)))
                }
                K::PageDown => view.scroll = view.scroll.saturating_add(6),
                K::PageUp => view.scroll = view.scroll.saturating_sub(6),
                K::Esc | K::Char('r') => view.show(&app, Page::Sessions, vec![])?,
                K::Char('h') => view.show(&app, Page::Reports, vec![])?,
                K::Enter if view.page == Page::Models && !view.items.is_empty() => {
                    app.set(&view.items[i])?;
                    view.model = view.items[i].clone();
                    view.show(&app, Page::Sessions, vec![])?
                }
                K::Char('m') => {
                    let app = app.clone();
                    let tx = tx.clone();
                    busy = Some("   Loading models…");
                    std::thread::spawn(move || {
                        let _ = tx.send(app.models().map(Reply::Models));
                    });
                }
                K::Enter | K::Char('c' | 'a' | 'A')
                    if view.page == Page::Sessions && !view.files.is_empty() =>
                {
                    let review = matches!(key.code, K::Char('a' | 'A'));
                    let files = if matches!(key.code, K::Char('c' | 'A')) {
                        view.files.iter().take(5).cloned().collect()
                    } else {
                        vec![view.files[i].clone()]
                    };
                    let app = app.clone();
                    let tx = tx.clone();
                    busy = Some(if review {
                        "   Reviewing…"
                    } else {
                        "   Saving…"
                    });
                    std::thread::spawn(move || {
                        let _ = tx.send(
                            load(&files)
                                .and_then(|d| app.save(&d, review, ""))
                                .map(|v| Reply::Report(describe(&v, true))),
                        );
                    });
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = res {
            view.scroll = 0;
            view.body = clean(&format!("{e:#}"))
        }
    }
    Ok(())
}
