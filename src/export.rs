use super::*;
use std::fmt::Write as _;

fn number(v: &Value) -> String {
    v.as_u64().map_or_else(|| "未知".into(), |n| n.to_string())
}
fn markdown(v: &Value, local_only: bool) -> String {
    let mut out = String::from("# Gap Doctor · 会话诊断报告\n\n");
    let id = v["id"].as_str().unwrap_or_default();
    let date = Uuid::parse_str(id)
        .ok()
        .and_then(|u| u.get_timestamp())
        .and_then(|t| chrono::DateTime::from_timestamp(t.to_unix().0 as i64, 0))
        .map(|d| d.to_rfc3339())
        .unwrap_or_default();
    writeln!(out,"报告时间：{date}  \n报告编号：`{id}`\n\n> 本报告是审核时的快照。工具错误不等于任务失败，模型意见需结合证据复核。未附原始会话、命令或文件内容。\n").unwrap();
    if !local_only && let Some(md) = v["review"]["diagnosis"].as_str() {
        writeln!(
            out,
            "## 模型审核 · {} · {}\n\n**生成报告时{}**\n\n{md}\n\n---\n",
            incremental::label(&v["review"]),
            v["review"]["model"].as_str().unwrap_or_default(),
            usage::label(&v["review"])
        )
        .unwrap();
    }
    out.push_str("## 会话概览\n\n|会话|结束状态|请求|工具结果|工具错误|输入 Token|输出 Token|压缩|\n|---|---|---:|---:|---:|---:|---:|---:|\n");
    for s in v["overview"]["sessions"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "|{}|{}|{}|{}|{}|{}|{}|{}|",
            s["session"],
            s["status"].as_str().unwrap_or("未知"),
            number(&s["requests"]),
            number(&s["observed_tools"]),
            number(&s["errors"]),
            number(&s["input"]),
            number(&s["output"]),
            number(&s["compactions"])
        )
        .unwrap();
    }
    out.push_str("\n## 本地发现与建议\n\n");
    match v["diagnosis"].as_array() {
        Some(rows) if rows.is_empty() => out.push_str("未命中现有诊断规则。\n"),
        Some(rows) => {
            for f in rows {
                writeln!(
                    out,
                    "- 会话 {} · **{}** · `{}` × {} · ref {}：{}",
                    f["session"],
                    f["level"].as_str().unwrap_or_default(),
                    f["code"].as_str().unwrap_or_default(),
                    f["count"],
                    f["refs"],
                    f["next"].as_str().unwrap_or_default()
                )
                .unwrap();
            }
        }
        None => out.push_str("历史版本未记录分级诊断。\n"),
    }
    for (i, a) in v["analysis"].as_array().into_iter().flatten().enumerate() {
        writeln!(
            out,
            "\n### 会话 {} · 执行摘要\n\n```text\n{}\n```",
            i + 1,
            analysis::summary(i + 1, a).trim()
        )
        .unwrap();
    }
    out.push_str("\n## 脱敏证据索引\n\n按 ref 回查。序号对应原日志非空记录，调用指向模型步骤。\n\n|ref|会话|序号|事件|工具 / 状态|调用|异常|\n|---:|---:|---:|---|---|---:|---|\n");
    for r in v["timeline"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "|{}|{}|{}|{}|{}|{}|{}|",
            r["ref"],
            r["session"],
            r["sequence"],
            r["type"].as_str().unwrap_or(""),
            r["tool"].as_str().or(r["status"].as_str()).unwrap_or(""),
            r["call_ref"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            r["symptom"]
                .as_str()
                .unwrap_or(if r["error"] == true { "报错" } else { "" })
        )
        .unwrap();
    }
    out
}
impl App {
    pub fn export(&self, id: &str, output: Option<PathBuf>, local_only: bool) -> Result<PathBuf> {
        let v = self.report(id)?;
        let text = markdown(&v, local_only);
        let path = if let Some(p) = output {
            absolute(p)?
        } else {
            let dir = self.home.join("exports");
            fs::create_dir_all(&dir)?;
            let suffix = if local_only { "-local" } else { "" };
            dir.join(format!("gap-doctor-{id}{suffix}.md"))
        };
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == text.len() as u64)
            && fs::read(&path)? == text.as_bytes()
        {
            return Ok(path);
        }
        let mut tmp =
            tempfile::NamedTempFile::new_in(path.parent().context("missing export directory")?)?;
        tmp.write_all(text.as_bytes())?;
        tmp.persist_noclobber(&path)
            .with_context(|| format!("无法导出到 {}，不会覆盖已有文件", path.display()))?;
        Ok(path)
    }
}
