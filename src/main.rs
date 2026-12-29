mod analysis;
mod closure;
mod delivery;
mod diagnosis;
mod evidence;
mod export;
mod incremental;
mod journal;
mod markdown;
mod monitor;
mod outcomes;
mod signals;
mod store;
mod test_runs;
mod tui;
mod usage;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use evidence::Evidence;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    version,
    about = "Inspect local Gap sessions. Run without arguments for the interactive dashboard."
)]
struct Cli {
    #[command(subcommand)]
    action: Option<Action>,
}
#[derive(Subcommand)]
enum Action {
    /// Sample a live Linux process and session file, printing NDJSON
    Monitor {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        session: String,
        #[arg(long, default_value_t = 60)]
        samples: u32,
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
    },
    /// List session IDs and paths, newest first
    Sessions,
    /// Inspect one or more sessions locally. Use --review for a model verdict.
    Audit {
        #[arg(long, conflicts_with = "last")]
        session: Option<String>,
        #[arg(long)]
        last: Option<usize>,
        #[arg(long)]
        review: bool,
        /// Reuse or extend a single-session review
        #[arg(long, requires = "review", conflicts_with = "ask")]
        incremental: bool,
        /// Print a concise local diagnosis instead of the full JSON timeline
        #[arg(long)]
        summary: bool,
        /// Include this question verbatim in the model request
        #[arg(long, requires = "review")]
        ask: Option<String>,
        /// Attach user-supplied independent checks (passed/total) for one named session
        #[arg(long, requires = "session", conflicts_with = "incremental")]
        acceptance: Option<String>,
    },
    /// Show or change the review model (provider/model)
    Model { route: Option<String> },
    /// Query connected models via the Gap CLI
    Models,
    /// List saved reports or print one by ID
    Reports {
        id: Option<String>,
        #[arg(long, requires = "id")]
        event: Option<usize>,
    },
    /// Export one portable Markdown report. Use --local-only to omit model text.
    Export {
        id: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        local_only: bool,
    },
    /// Compare two saved single-session reports locally (baseline, candidate)
    Compare { baseline: String, candidate: String },
}

#[derive(Clone)]
struct App {
    gap: PathBuf,
    home: PathBuf,
    exe: PathBuf,
    review_task: Option<tui::ReviewControl>,
}
fn absolute(p: PathBuf) -> Result<PathBuf> {
    Ok(std::path::absolute(p)?)
}
impl App {
    fn open() -> Result<Self> {
        let user = dirs::home_dir().context("home unavailable")?;
        let bin = env::current_exe()?;
        let beside = bin.parent().context("no executable directory")?;
        let portable = cfg!(windows);
        let base = if portable { beside } else { user.as_path() };
        let gap = absolute(
            env::var_os("GAP_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| base.into())
                .join(".gap-harness"),
        )?;
        let home = absolute(
            env::var_os("GAP_DOCTOR_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| base.join(".gap-doctor")),
        )?;
        let name = if cfg!(windows) {
            "gap-harness.exe"
        } else {
            "gap-harness"
        };
        let exe = match env::var_os("GAP_HARNESS_BIN") {
            Some(path) => absolute(path.into())?,
            None if beside.join(name).is_file() => beside.join(name),
            None => PathBuf::from(name),
        };
        Ok(Self {
            gap,
            home,
            exe,
            review_task: None,
        })
    }
    fn route(&self) -> Result<Option<String>> {
        if let Some(control) = &self.review_task {
            return Ok(Some(control.route.clone()));
        }
        let path = self.home.join("model.json");
        if path.try_exists()? {
            return Ok(Some(serde_json::from_slice(&fs::read(path)?)?));
        }
        let old = self.gap.join("doctor.json");
        if !old.try_exists()? {
            return Ok(None);
        }
        let v: Value = serde_json::from_slice(&fs::read(old)?)?;
        Ok(Some(format!(
            "{}/{}",
            v["provider"].as_str().context("missing provider")?,
            v["model"].as_str().context("missing model")?
        )))
    }
    fn set(&self, route: &str) -> Result<()> {
        split(route)?;
        fs::create_dir_all(&self.home)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.home)?;
        serde_json::to_writer(&mut tmp, route)?;
        tmp.persist(self.home.join("model.json"))?;
        Ok(())
    }
    fn child(&self, dir: &Path) -> Command {
        let mut c = Command::new(&self.exe);
        c.current_dir(dir)
            .env("GAP_HOME", dir)
            .env("GAP_DISABLE_SUBAGENTS", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, name) in [
            ("GAP_AUTH_PATH", "auth.json"),
            ("GAP_PROVIDERS_PATH", "providers.json"),
        ] {
            let p = env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| self.gap.join(name));
            c.env(key, p);
        }
        c
    }
    fn models(&self) -> Result<Vec<String>> {
        let dir = tempfile::tempdir()?;
        // --list-models returns only the selected provider. Keep available
        // catalogs if a different endpoint is offline.
        let mut models = Vec::new();
        for provider in ["codebuddy", "codex", "custom"] {
            let out = self
                .child(dir.path())
                .args(["-P", provider, "--list-models"])
                .output()?;
            if !out.status.success() {
                continue;
            }
            for line in String::from_utf8(out.stdout)?.lines() {
                if let Some((route, _)) = line.split_once('\t')
                    && split(route).is_ok()
                {
                    models.push(route.to_owned());
                }
            }
        }
        models.sort();
        models.dedup();
        ensure!(!models.is_empty(), "no models available");
        Ok(models)
    }
    fn review(&self, packet: Value, question: &str, route: String) -> Result<Value> {
        let (provider, model) = split(&route)?;
        let dir = tempfile::tempdir()?;
        use std::io::{Read, Seek};
        // File-backed stdio keeps cancellation independent of both pipe buffers.
        let mut input = tempfile::tempfile()?;
        let mut output = tempfile::tempfile()?;
        let prompt = format!(
            "用中文审核脱敏执行记录。首节必须是「任务结果与用户反馈」，分列工程执行、验证结果、用户目标达成三项判断及证据，摘要优先说明对用户影响最大的差距。先检查各 session 的 outcomes.feedback，引用用户日志 sequence（不是 ref）及关联事件 ref。若有负面信号，必须分析此前通过的检查是否覆盖该质量维度、后续改动和复验、是否有用户确认；提出能直接检验该维度的最小验收方法。kind/category/relation 是启发式推测，不是用户原话；前后关联不证明同一目标或因果。区分需求变化、缺陷返工与中断续跑，不把继续、沉默或自动化通过视为满意。无证据时明确未知，不臆造目标。随后简述纠错效率、浪费、异常指标及潜在框架缺陷，有跨会话证据才总结模式。引用 session 和 ref，区分可证事实、假设及最小验证方法。错误计数不能证明归因。缺失指标未知，完成不等于正确。signals 仅为输出特征，follow_up 为同目标后续操作，不证明已修复；background_notice 来自日志通知，verification_conflict 需复核。transition 是后续证据：partial_export_check 表示 CLI 导出和内容检查有通过迹象，但未确认原产物；recheck_exit_zero 表示重跑退出零。shell_check.stages 是静态命令阶段，不是逐段退出码。write_signals_before_observation 只计任务观测之间的编辑信号，不证明并发写入或版本变化。delivery 中独立验收为用户提供；区别运行中断、测试摘要与交付。测试计数非唯一用例，转失败或数量下降需核对范围；事件间隔不等于推理耗时。只回答调查报告，不使用工具。重点问题：{question}\n{}",
            packet
        );
        input.write_all(prompt.as_bytes())?;
        input.rewind()?;
        let cancelled = || self.review_task.as_ref().is_some_and(|t| t.cancelled());
        ensure!(!cancelled(), "审核已取消");
        let mut child = self
            .child(dir.path())
            .args([
                "--no-tools",
                "--json",
                "--max-requests",
                "1",
                "--timeout",
                "180",
                "-P",
                provider,
                "-m",
                model,
                "-p",
                "-",
            ])
            .stdin(input)
            .stdout(output.try_clone()?)
            .spawn()
            .context("cannot launch gap-harness")?;
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if cancelled() || started.elapsed().as_secs() >= 190 {
                let _ = child.kill();
                child.wait()?;
                anyhow::bail!("审核已取消或超时")
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        output.rewind()?;
        let mut text = String::new();
        output.read_to_string(&mut text)?;
        let result: Value = serde_json::from_str(
            text.lines()
                .last()
                .context("no response, check gap-harness --no-tools support")?,
        )?;
        ensure!(
            status.success()
                && result["status"] == "completed"
                && result["text"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
            "review failed, check credentials and model"
        );
        Ok(json!({"model":route,"diagnosis":result["text"],"usage":result["usage"]}))
    }
    fn save(&self, data: &Evidence, review: bool, question: &str) -> Result<Value> {
        self.save_mode(data, review, question, None)
    }
    fn save_mode(
        &self,
        data: &Evidence,
        review: bool,
        question: &str,
        incremental: Option<&Path>,
    ) -> Result<Value> {
        let mut db = self.db()?;
        let id = Uuid::now_v7().to_string();
        let mut report = json!({"schema":2,"analysis":data.analyses,"id":id,"overview":data.overview(),"timeline":data.rows,"diagnosis":diagnosis::findings(data)});
        let mut failure = None;
        if review {
            match self.review_mode(data, question, incremental)? {
                incremental::Outcome::Cached(mut old) => {
                    // UI action metadata only; never change the saved snapshot or JSON API.
                    if self.review_task.is_some() {
                        old["reused"] = json!(true);
                    }
                    return Ok(old);
                }
                incremental::Outcome::New(Ok(v)) => report["review"] = v,
                incremental::Outcome::New(Err(e)) => {
                    report["review_error"] = json!(e.to_string());
                    failure = Some(e)
                }
            }
        }
        if let Some(control) = &self.review_task {
            control.begin_commit()?;
        }
        store::insert(&mut db, &report, &data.sources)?;
        if let Some(err) = failure {
            return Err(err.context(format!("local report saved as {id}")));
        }
        Ok(report)
    }
    fn reports_list(&self) -> Result<Vec<String>> {
        Ok(self
            .db()?
            .prepare("SELECT id FROM reports ORDER BY id DESC")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    fn report(&self, id: &str) -> Result<Value> {
        let (raw, md): (Vec<u8>, Option<String>) = self.db()?.query_row(
            "SELECT payload,markdown FROM reports WHERE id=?1",
            [Uuid::parse_str(id)?.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut v: Value = rmp_serde::from_slice(&raw)?;
        if let Some(md) = md {
            v["review"]["diagnosis"] = json!(md);
        }
        Ok(v)
    }
}
fn split(route: &str) -> Result<(&str, &str)> {
    let (provider, model) = route.split_once('/').context("use provider/model")?;
    ensure!(
        !provider.is_empty()
            && !model.is_empty()
            && !route.contains(char::is_whitespace)
            && !route.contains(char::is_control),
        "invalid route"
    );
    Ok(match provider {
        "codex" | "codebuddy" | "custom" => (provider, model),
        _ => ("custom", route),
    })
}
fn load(files: &[PathBuf]) -> Result<Evidence> {
    ensure!((1..=50).contains(&files.len()), "select 1 to 50 sessions");
    let mut data = Evidence::default();
    for p in files {
        data.add(p)
            .with_context(|| format!("cannot inspect {}", p.display()))?
    }
    Ok(data)
}
fn main() -> Result<()> {
    let cli = Cli::parse();
    let app = App::open()?;
    if matches!(
        cli.action,
        None | Some(
            Action::Export { .. }
                | Action::Audit { .. }
                | Action::Reports { .. }
                | Action::Compare { .. }
        )
    ) {
        app.import_legacy()?;
    }
    match cli.action {
        None => tui::run(app)?,
        Some(Action::Monitor {
            pid,
            session,
            samples,
            interval_ms,
        }) => monitor::run(&app, pid, &session, samples, interval_ms)?,
        Some(Action::Sessions) => {
            for p in journal::list(&app.gap)? {
                println!("{}", p.display())
            }
        }
        Some(Action::Model { route }) => {
            if let Some(r) = route {
                app.set(&r)?
            }
            println!("{}", app.route()?.as_deref().unwrap_or("local only"))
        }
        Some(Action::Models) => {
            for m in app.models()? {
                println!("{m}")
            }
        }
        Some(Action::Export {
            id,
            output,
            local_only,
        }) => println!("{}", app.export(&id, output, local_only)?.display()),
        Some(Action::Compare {
            baseline,
            candidate,
        }) => println!(
            "{}",
            serde_json::to_string_pretty(&diagnosis::compare(
                &app.report(&baseline)?,
                &app.report(&candidate)?
            )?)?
        ),
        Some(Action::Reports { id, event }) => {
            if let Some(id) = id {
                let v = app.report(&id)?;
                if let Some(n) = event {
                    let rows = v["timeline"].as_array().context("no timeline")?;
                    ensure!(n > 0 && n <= rows.len(), "event ref out of range");
                    let row = &rows[n - 1];
                    let around = rows[n.saturating_sub(3)..(n + 2).min(rows.len())]
                        .iter()
                        .filter(|r| r["session"] == row["session"])
                        .collect::<Vec<_>>();
                    println!("{}", json!({"event":row,"context":around}));
                } else {
                    println!("{v}")
                }
            } else {
                for id in app.reports_list()? {
                    println!("{id}")
                }
            }
        }
        Some(Action::Audit {
            session,
            last,
            review,
            incremental,
            summary,
            ask,
            acceptance,
        }) => {
            let mut files = journal::list(&app.gap)?;
            if let Some(id) = session {
                files.retain(|p| p.file_stem().and_then(|n| n.to_str()) == Some(&id));
                ensure!(files.len() == 1, "session ID missing or ambiguous")
            } else {
                let n = last.unwrap_or(1);
                ensure!((1..=50).contains(&n), "--last must be 1..50");
                files.truncate(n)
            }
            ensure!(
                !incremental || files.len() == 1,
                "--incremental requires one session"
            );
            let mut data = load(&files)?;
            if let Some(s) = acceptance {
                delivery::accept(&mut data, &s)?;
            }
            let report = app.save_mode(
                &data,
                review,
                ask.as_deref().unwrap_or(""),
                if incremental { Some(&files[0]) } else { None },
            )?;
            if summary {
                println!("{}", tui::describe(&report, false));
            } else {
                println!("{report}");
            }
        }
    }
    Ok(())
}
