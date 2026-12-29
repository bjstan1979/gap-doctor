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
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(crate) struct ReviewControl {
    pub route: String,
    state: Arc<AtomicU8>,
}
impl ReviewControl {
    fn cancel(&self) -> bool {
        self.state
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
    pub fn cancelled(&self) -> bool {
        self.state.load(Ordering::SeqCst) == 1
    }
    pub fn begin_commit(&self) -> Result<()> {
        ensure!(
            self.state
                .compare_exchange(0, 2, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok(),
            "审核已取消"
        );
        Ok(())
    }
}
struct ReviewJob {
    files: Vec<PathBuf>,
    source: PathBuf,
    control: ReviewControl,
    started: Instant,
    worker: std::thread::JoinHandle<Result<Value>>,
    export: bool,
}
#[derive(Default)]
struct Jobs(Vec<ReviewJob>);
impl Drop for Jobs {
    fn drop(&mut self) {
        for j in &self.0 {
            j.control.cancel();
        }
        for j in self.0.drain(..) {
            let _ = j.worker.join();
        }
    }
}
impl Jobs {
    fn find(&self, p: &Path) -> Option<&ReviewJob> {
        self.0.iter().find(|j| j.files.iter().any(|f| f == p))
    }
    fn start(
        &mut self,
        mut app: App,
        source: PathBuf,
        files: Vec<PathBuf>,
        incremental: bool,
        export: bool,
    ) -> Result<()> {
        ensure!(
            !files.iter().any(|p| self.find(p).is_some()),
            "该会话正在审核，请勿重复提交"
        );
        ensure!(
            self.0.len() < 2,
            "已有 2 个审核任务，请等待或按 x 取消选中任务"
        );
        let control = ReviewControl {
            route: app.route()?.context("请先按 m 选择模型")?,
            state: Arc::default(),
        };
        app.review_task = Some(control.clone());
        let inputs = files.clone();
        let worker = std::thread::Builder::new().spawn(move || {
            let d = load(&inputs)?;
            app.save_mode(&d, true, "", incremental.then_some(inputs[0].as_path()))
        })?;
        self.0.push(ReviewJob {
            source,
            files,
            control,
            started: Instant::now(),
            worker,
            export,
        });
        Ok(())
    }
}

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
    body: Text<'static>,
    notice: String,
    displayed: Option<String>,
    reviews: store::Reviews,
    labels: Vec<String>,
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
    if !timeline && let Some(s) = v["review"]["diagnosis"].as_str() {
        text += &format!(
            "\nModel review  ·  {}\n生成报告时{}\n{}\n",
            v["review"]["model"],
            usage::label(&v["review"]),
            s
        )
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
            text += "完整事件已保存，使用 reports --event 查看。\n"
        }
    }
    clean(&text)
}
fn stamp(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%m-%d %H:%M")
        .to_string()
}
fn session_label(p: &Path, reviewed: bool) -> String {
    use std::io::{BufRead, Read};
    let mut title = None;
    if let Ok(f) = fs::File::open(p) {
        for s in io::BufReader::new(f.take(512 * 1024))
            .lines()
            .map_while(Result::ok)
        {
            if let Ok(v) = serde_json::from_str::<Value>(&s)
                && v["message"]["role"] == "user"
                && let Some(t) = v["message"]["content"].as_str().map(str::trim)
                && !t.is_empty()
                && ![
                    "[Alarm ringing]",
                    "[Background task update]",
                    "[Harness recovery]",
                    "[Channel wakeup]",
                    "[checkpoint rollback completed]",
                ]
                .iter()
                .any(|x| t.starts_with(x))
            {
                title = Some(
                    clean(t)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(100)
                        .collect::<String>(),
                );
                break;
            }
        }
    }
    let work = p
        .parent()
        .and_then(|d| fs::read_to_string(d.join(".cwd")).ok())
        .or_else(|| fs::read_to_string(p.with_extension("cwd")).ok())
        .unwrap_or_default();
    let name = work
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("未知项目");
    let time = p
        .metadata()
        .and_then(|m| m.modified())
        .map(stamp)
        .unwrap_or_default();
    format!(
        "{}{}\n{} · {}",
        if reviewed { "✓ " } else { "" },
        title.as_deref().unwrap_or("未命名会话"),
        time,
        clean(name).replace('\n', " ")
    )
}
fn document(v: &Value, stale: bool) -> Text<'static> {
    let mut doc = Text::default();
    if let Some(md) = v["review"]["diagnosis"].as_str() {
        let n = v["overview"]["sessions"].as_array().map_or(0, Vec::len);
        doc.push_line(
            format!(
                "{} · {}",
                if n > 1 {
                    format!("联合审核（{n} 个会话）")
                } else {
                    "模型审核".into()
                },
                clean(v["review"]["model"].as_str().unwrap_or(""))
            )
            .cyan(),
        );
        doc.push_line(incremental::label(&v["review"]).gray());
        doc.push_line(format!("生成报告时{}", usage::label(&v["review"])).cyan());
        if let Some(n) = v["review"]["omitted_rows"].as_u64().filter(|n| *n > 0) {
            doc.push_line(format!("审核包因容量限制省略 {n} 条事件").yellow());
        }
        if stale {
            doc.push_line("会话已更新，以下为上次审核。按 F2 重新审核。".yellow());
        }
        doc.push_line("");
        doc.lines.extend(markdown::render(&clean(md)).lines);
        doc.push_line("── 审核时的本地诊断 ──".cyan());
    }
    doc.lines.extend(Text::from(describe(v, true)).lines);
    doc
}
impl View {
    fn export(&mut self, app: &App) {
        if let Some(id) = &self.displayed {
            self.notice = match app.export(id, None, false) {
                Ok(path) => format!(" ✓ 已导出 Markdown · 可直接发送此文件\n {}", path.display()),
                Err(e) => format!("导出失败：{e:#}"),
            };
        }
    }
    fn select(&mut self, app: &App, i: usize) {
        self.scroll = 0;
        self.displayed = None;
        self.state.select((!self.items.is_empty()).then_some(i));
        let Some(item) = self.items.get(i) else {
            self.body = "No entries. Press r to refresh sessions.".into();
            return;
        };
        let result = match self.page {
            Page::Sessions => {
                if let Some((id, digest)) = self.reviews.get(&store::key(&self.files[i])) {
                    app.report(id).map(|v| {
                        use sha2::Digest;
                        use std::io::Read;
                        let mut h = sha2::Sha256::new();
                        let current = fs::File::open(&self.files[i])
                            .and_then(|f| io::copy(&mut f.take(64 * 1024 * 1024 + 1), &mut h))
                            .is_ok()
                            && h.finalize()[..] == digest[..];
                        self.displayed = Some(id.clone());
                        let mut doc = document(&v, !current);
                        if !current {
                            let message = load(&self.files[i..=i])
                                .ok()
                                .and_then(|d| {
                                    if d.sessions[0]["torn"] == true
                                        || !incremental::appended(
                                            &self.files[i],
                                            &v,
                                            digest,
                                            &d.sources[0].1,
                                        )
                                        .ok()?
                                    {
                                        return None;
                                    }
                                    incremental::delta(&d, &v)
                                })
                                .map(|d| {
                                    format!(
                                        "新增 {} 事件 · {} 工具 · {} 编辑 · {} 错误 · {} 压缩",
                                        d["events"],
                                        d["tools"],
                                        d["edits"],
                                        d["errors"],
                                        d["compactions"]
                                    )
                                })
                                .unwrap_or_else(|| "无法确认连续追加 · 需重新核实基线".into());
                            doc.lines.insert(0, Line::from(message).yellow());
                        }
                        doc
                    })
                } else {
                    load(&self.files[i..=i]).map(|d|Text::from(describe(&json!({"overview":d.overview(),"analysis":d.analyses,"diagnosis":diagnosis::findings(&d)}),false)))
                }
            }
            Page::Reports => app.report(item).map(|v| {
                self.displayed = Some(item.clone());
                document(&v, false)
            }),
            Page::Models => Ok(format!(
                "Press Enter to use {} for future reviews.\nYour main agent is unchanged.",
                clean(item)
            )
            .into()),
        };
        self.body = result.unwrap_or_else(|e| clean(&format!("{e:#}")).into());
    }
    fn show(&mut self, app: &App, page: Page, models: Vec<String>) -> Result<()> {
        let items = match page {
            Page::Sessions => {
                self.files = journal::list(&app.gap)?;
                self.reviews = app.reviews()?;
                self.files
                    .iter()
                    .map(|p| session_label(p, self.reviews.contains_key(&store::key(p))))
                    .collect()
            }
            Page::Reports => app.reports_list()?,
            Page::Models => models,
        };
        self.labels = if page == Page::Reports {
            let db = app.db()?;
            let names = journal::list(&app.gap)?
                .into_iter()
                .map(|p| (store::key(&p), p))
                .collect::<std::collections::HashMap<_, _>>();
            let mut q = db.prepare("SELECT model, sessions, markdown IS NOT NULL, (SELECT session_key FROM sources WHERE report=id LIMIT 1) FROM reports WHERE id=?1")?;
            items
                .iter()
                .map(|id| {
                    q.query_row([id], |r| {
                        let model: Option<String> = r.get(0)?;
                        let n: usize = r.get(1)?;
                        let review: bool = r.get(2)?;
                        let time = Uuid::parse_str(id)
                            .ok()
                            .and_then(|id| id.get_timestamp())
                            .map(|t| {
                                stamp(
                                    std::time::UNIX_EPOCH
                                        + std::time::Duration::from_secs(t.to_unix().0),
                                )
                            })
                            .unwrap_or_default();
                        let title = r
                            .get::<_, Option<Vec<u8>>>(3)?
                            .and_then(|key| names.get(&key))
                            .filter(|_| n == 1)
                            .map(|p| {
                                session_label(p, false)
                                    .lines()
                                    .next()
                                    .unwrap_or_default()
                                    .to_owned()
                            })
                            .unwrap_or_else(|| model.unwrap_or_else(|| format!("{n} 个会话")));
                        Ok(format!(
                            "{title}\n{time} · {} · {n} 会话",
                            if review {
                                "模型审核"
                            } else {
                                "本地诊断"
                            }
                        ))
                    })
                })
                .collect::<rusqlite::Result<_>>()?
        } else {
            items.clone()
        };
        self.items = items;
        self.page = page;
        self.state = ListState::default();
        self.select(app, 0);
        Ok(())
    }
    fn draw(&mut self, f: &mut Frame, busy: Option<&str>, jobs: &Jobs) {
        let width = usize::from(f.area().width.max(1));
        let rows = self
            .notice
            .lines()
            .map(|s| Line::raw(s).width().div_ceil(width))
            .sum::<usize>()
            .max(1);
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(1 + rows.min(5) as u16),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(f.area());
        f.render_widget(
            Paragraph::new(Text::from_iter(
                std::iter::once(Line::from(vec![
                    " GAP DOCTOR  ".cyan().bold(),
                    clean(&self.model).gray(),
                    busy.map(str::to_owned)
                        .unwrap_or_else(|| {
                            if jobs.0.is_empty() {
                                "   ·   本地".into()
                            } else {
                                format!("   审核中 {}/2 · x 取消", jobs.0.len())
                            }
                        })
                        .yellow(),
                ]))
                .chain(self.notice.lines().map(|s| {
                    Line::raw(s)
                        .fg(if self.notice.starts_with("导出失败") {
                            Color::Red
                        } else {
                            Color::Green
                        })
                        .bold()
                })),
            ))
            .wrap(Wrap { trim: false }),
            head,
        );
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
                .areas(body);
        let title = match self.page {
            Page::Sessions => " 会话 · ✓ 已审核 ",
            Page::Reports => " 历史报告 ",
            Page::Models => " Models ",
        };
        f.render_stateful_widget(
            List::new(self.labels.iter().enumerate().map(|(i, s)| {
                let active;
                let s = if self.page == Page::Sessions
                    && let Some(j) = jobs.find(&self.files[i])
                {
                    active = format!(
                        "{} {}s · {s}",
                        if j.control.cancelled() {
                            "取消中"
                        } else {
                            "审核中"
                        },
                        j.started.elapsed().as_secs()
                    );
                    &active
                } else {
                    s
                };
                let mut parts = s.lines();
                let mut title = String::new();
                let limit = left.width.saturating_sub(5) as usize;
                let mut width = 0;
                for ch in parts.next().unwrap_or_default().chars() {
                    width += Span::raw(ch.to_string()).width();
                    if width > limit {
                        title.push('…');
                        break;
                    }
                    title.push(ch);
                }
                let mut lines = vec![Line::from(clean(&title)).bold()];
                if let Some(meta) = parts.next() {
                    lines.push(Line::from(clean(meta)).dark_gray());
                }
                Text::from(lines)
            }))
            .block(Block::bordered().title(title))
            .highlight_style(Style::new().black().on_cyan().bold())
            .highlight_symbol("› "),
            left,
            &mut self.state,
        );
        f.render_widget(
            Paragraph::new(self.body.clone())
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0))
                .block(Block::bordered().title(" 诊断详情 ")),
            right,
        );
        let line = match self.page {
            Page::Sessions => "F2 增量  F3 完整  F4 联合  v 版本  Enter 导出  c 比较",
            Page::Models => "Enter set model",
            Page::Reports => "Enter 导出当前报告 .md",
        };
        f.render_widget(
            Paragraph::new(format!(
                " {line}\n r 会话   h 历史报告   m 选择模型   PgUp/Dn 滚动   q 退出"
            ))
            .cyan(),
            foot,
        );
    }
}
enum Reply {
    Models(Vec<String>),
    Report(Value, bool),
}
pub fn run(app: App) -> Result<()> {
    let mut view = View {
        page: Page::Sessions,
        files: vec![],
        items: vec![],
        state: ListState::default(),
        body: Text::default(),
        notice: String::new(),
        displayed: None,
        reviews: Default::default(),
        labels: vec![],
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
    let mut navigated = false;
    let mut choosing = false;
    let mut jobs = Jobs::default();
    let mut last_press: Option<(PathBuf, Instant)> = None;
    loop {
        let mut completed = None;
        if !choosing && let Some(index) = jobs.0.iter().position(|j| j.worker.is_finished()) {
            let job = jobs.0.remove(index);
            let active = job.files.contains(&job.source)
                && view.page == Page::Sessions
                && view.state.selected().and_then(|i| view.files.get(i)) == Some(&job.source);
            let title = session_label(&job.source, false)
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(16)
                .collect::<String>();
            let result = job
                .worker
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("审核线程异常退出")));
            if job.control.cancelled() {
                view.notice = format!(" 已取消审核 · {title}");
            } else if active {
                completed = Some(result.map(|v| Reply::Report(v, job.export)));
            } else {
                match result {
                    Ok(v) => {
                        view.reviews = app.reviews()?;
                        if view.page == Page::Sessions {
                            for (i, path) in view.files.iter().enumerate() {
                                if job.files.contains(path) {
                                    view.labels[i] = session_label(
                                        path,
                                        view.reviews.contains_key(&store::key(path)),
                                    );
                                }
                            }
                        }
                        let spend = usage::action(&v);
                        view.notice = format!(" ✓ {spend} · {title} · h 查看历史");
                        if job.export {
                            view.notice =
                                match app.export(v["id"].as_str().unwrap_or_default(), None, false)
                                {
                                    Ok(p) => {
                                        format!(" ✓ {spend} · 已导出 {title}\n {}", p.display())
                                    }
                                    Err(e) => format!("导出失败：{e}"),
                                };
                        }
                    }
                    Err(e) => view.notice = clean(&format!(" 审核失败 · {title} · {e:#}")),
                }
            }
        }
        let background = completed.is_none() && navigated;
        if !choosing
            && let Some(reply) = completed.or_else(|| {
                let r = rx.try_recv().ok()?;
                busy = None;
                Some(r)
            })
        {
            match reply {
                Ok(Reply::Models(_)) if background => {
                    view.notice = " 已切换页面，按 m 重新选择模型".into()
                }
                Ok(Reply::Report(v, export)) if background => {
                    view.notice = if export {
                        match app.export(v["id"].as_str().unwrap_or_default(), None, false) {
                            Ok(p) => format!(" ✓ 已导出 {}", p.display()),
                            Err(e) => format!("导出失败：{e}"),
                        }
                    } else {
                        " ✓ 本地报告已存入历史".into()
                    };
                }
                Ok(Reply::Models(m)) => view.show(&app, Page::Models, m)?,
                Ok(Reply::Report(v, export_after_save)) => {
                    view.scroll = 0;
                    view.reviews = app.reviews()?;
                    view.labels = view
                        .files
                        .iter()
                        .map(|p| session_label(p, view.reviews.contains_key(&store::key(p))))
                        .collect();
                    let kind = if v["review"].is_object() {
                        "模型审核"
                    } else {
                        "本地报告"
                    };
                    view.displayed = v["id"].as_str().map(str::to_owned);
                    view.notice = format!(" ✓ {kind}已存入历史 · Enter 导出 Markdown · h 查看历史");
                    if v["review"].is_object() {
                        view.notice = format!(" ✓ {} · Enter 导出", usage::action(&v));
                    }
                    view.body =
                        document(&v, !app.is_current(v["id"].as_str().unwrap_or_default())?);
                    if export_after_save {
                        view.export(&app);
                        if v["review"].is_object() {
                            view.notice = format!("{} · {}", usage::action(&v), view.notice);
                        }
                    }
                }
                Err(e) => view.notice = clean(&format!("{e:#}")),
            }
        }
        terminal.draw(|f| view.draw(f, busy, &jobs))?;
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release
            || key.kind == KeyEventKind::Repeat
                && matches!(key.code, K::Char('x') | K::F(2..=4) | K::Enter)
        {
            continue;
        }
        if key.code == K::Char('q')
            || key.code == K::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            break;
        }
        if busy.is_some()
            && matches!(
                key.code,
                K::Up | K::Down | K::Esc | K::Char('j' | 'k' | 'r' | 'h' | 'v')
            )
        {
            navigated = true;
        }
        if !matches!(key.code, K::PageDown | K::PageUp) {
            view.notice.clear();
        }
        let i = view.state.selected().unwrap_or(0);
        let res = (|| -> Result<()> {
            let mut local = false;
            let mut auto_export = false;
            let code = if choosing {
                choosing = false;
                match key.code {
                    K::Char('1') => {
                        local = true;
                        K::Enter
                    }
                    K::Char('2') => {
                        view.export(&app);
                        return Ok(());
                    }
                    K::Char('3') => {
                        auto_export = true;
                        K::F(2)
                    }
                    _ => return Ok(()),
                }
            } else {
                key.code
            };
            match code {
                K::Up | K::Char('k') => view.select(&app, i.saturating_sub(1)),
                K::Down | K::Char('j') => {
                    view.select(&app, (i + 1).min(view.items.len().saturating_sub(1)))
                }
                K::PageDown => view.scroll = view.scroll.saturating_add(6),
                K::PageUp => view.scroll = view.scroll.saturating_sub(6),
                K::Esc | K::Char('r') => view.show(&app, Page::Sessions, vec![])?,
                K::Char('h') => view.show(&app, Page::Reports, vec![])?,
                K::Char('v') if view.page == Page::Sessions && !view.files.is_empty() => {
                    let key = store::key(&view.files[i]);
                    let db = app.db()?;
                    let versions=db.prepare("SELECT report FROM sources JOIN reports ON id=report WHERE session_key=?1 AND markdown IS NOT NULL ORDER BY report DESC")?.query_map([key],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    if versions.is_empty() {
                        view.notice = " 尚无审核版本".into();
                    } else {
                        view.show(&app, Page::Reports, vec![])?;
                        let mut names = std::mem::take(&mut view.items)
                            .into_iter()
                            .zip(std::mem::take(&mut view.labels))
                            .collect::<std::collections::HashMap<_, _>>();
                        for (j, id) in versions.iter().enumerate() {
                            if let Some(label) = names.remove(id) {
                                view.labels
                                    .push(format!("V{} · {label}", versions.len() - j));
                                view.items.push(id.clone());
                            }
                        }
                        view.select(&app, 0);
                        view.notice = " 当前会话审核版本 · Esc 返回".into();
                    }
                }
                K::Enter if view.page == Page::Models && !view.items.is_empty() => {
                    app.set(&view.items[i])?;
                    view.model = view.items[i].clone();
                    view.show(&app, Page::Sessions, vec![])?
                }
                K::Char('x') if view.page == Page::Sessions && !view.files.is_empty() => {
                    view.notice = match jobs.find(&view.files[i]) {
                        None => " 当前会话没有进行中的审核",
                        Some(j) if j.control.cancel() => " 正在取消审核…",
                        Some(_) => " 审核正在结束",
                    }
                    .into();
                }
                K::Char('m') => {
                    if busy.is_some() {
                        view.notice = " 正在处理其他本地操作，请稍后重试".into();
                        return Ok(());
                    }
                    navigated = false;
                    let app = app.clone();
                    let tx = tx.clone();
                    busy = Some("   Loading models…");
                    std::thread::spawn(move || {
                        let _ = tx.send(app.models().map(Reply::Models));
                    });
                }
                K::Enter if view.displayed.is_some() && !local => {
                    if view.page == Page::Sessions
                        && let Some(id) = &view.displayed
                        && !app.is_current(id)?
                    {
                        choosing = true;
                        view.notice=" 会话已更新或不可核实：1 最新本地诊断   2 原报告   3 模型审核后导出   Esc 取消".into();
                    } else {
                        view.export(&app)
                    }
                }
                K::Enter | K::Char('c') | K::F(2..=4)
                    if view.page == Page::Sessions && !view.files.is_empty() =>
                {
                    let review = matches!(code, K::F(2..=4));
                    let files = if matches!(code, K::Char('c') | K::F(4)) {
                        view.files.iter().take(5).cloned().collect()
                    } else {
                        vec![view.files[i].clone()]
                    };
                    if review {
                        let p = &view.files[i];
                        let rapid = last_press.as_ref().is_some_and(|(prev, t)| {
                            prev == p && t.elapsed() < Duration::from_millis(700)
                        });
                        last_press = Some((p.clone(), Instant::now()));
                        if rapid && !auto_export {
                            view.notice = " 已忽略连续按键，请勿重复提交".into();
                            return Ok(());
                        }
                        match jobs.start(
                            app.clone(),
                            p.clone(),
                            files,
                            code == K::F(2),
                            auto_export,
                        ) {
                            Ok(()) => view.notice = " 审核已启动 · 可切换会话，按 x 取消".into(),
                            Err(e) => view.notice = clean(&format!(" {e}")),
                        }
                        return Ok(());
                    }
                    if busy.is_some() {
                        view.notice = " 正在处理其他本地操作，请稍后重试".into();
                        return Ok(());
                    }
                    navigated = false;
                    let app = app.clone();
                    let tx = tx.clone();
                    busy = Some(if code == K::Enter {
                        "   正在导出…"
                    } else {
                        "   正在保存…"
                    });
                    std::thread::spawn(move || {
                        let _ = tx.send(
                            load(&files)
                                .and_then(|d| app.save(&d, false, ""))
                                .map(|v| Reply::Report(v, auto_export || code == K::Enter)),
                        );
                    });
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = res {
            view.scroll = 0;
            view.body = clean(&format!("{e:#}")).into()
        }
    }
    Ok(())
}
