use super::*;

pub fn run(app: &App, pid: u32, session: &str, samples: u32, interval_ms: u64) -> Result<()> {
    ensure!(
        cfg!(target_os = "linux"),
        "live sampling requires Linux /proc"
    );
    ensure!(
        pid > 0 && (1..=86400).contains(&samples) && (50..=60000).contains(&interval_ms),
        "require pid>0, samples 1..86400 and interval-ms 50..60000"
    );
    let paths = journal::list(&app.gap)?
        .into_iter()
        .filter(|p| p.file_stem().and_then(|v| v.to_str()) == Some(session))
        .collect::<Vec<_>>();
    ensure!(paths.len() == 1, "session ID missing or ambiguous");
    let root = PathBuf::from(format!("/proc/{pid}"));
    let identity = || -> Result<u64> {
        let stat = fs::read_to_string(root.join("stat"))?;
        Ok(stat
            .rsplit_once(')')
            .context("proc stat")?
            .1
            .split_whitespace()
            .nth(19)
            .context("proc start")?
            .parse()?)
    };
    let start = identity()?;
    let clock = std::time::Instant::now();
    let mut peak = 0;
    let mut first = None;
    let mut last = (0, 0);
    let mut count = 0;
    let mut out = std::io::stdout().lock();
    for i in 0..samples {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(interval_ms));
        }
        if !root.exists() {
            break;
        }
        let status = fs::read_to_string(root.join("status"))?;
        let metric = |key: &str| {
            status.lines().find_map(|s| {
                s.strip_prefix(key)?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        };
        if status.lines().any(|s| s.starts_with("State:\tZ")) {
            break;
        }
        let rss = metric("VmRSS:").context("RSS unavailable")?;
        let fd = fs::read_dir(root.join("fd")).ok().map(|f| f.count());
        let bytes = fs::metadata(&paths[0])?.len();
        ensure!(identity()? == start, "PID changed during sampling");
        first.get_or_insert((rss, bytes));
        last = (rss, bytes);
        peak = peak.max(rss);
        count += 1;
        writeln!(
            out,
            "{}",
            json!({"type":"sample","elapsed_ms":clock.elapsed().as_millis(),"rss_kib":rss,"threads":metric("Threads:"),"fds":fd,"journal_bytes":bytes})
        )?;
    }
    let (rss, bytes) = first.context("no samples")?;
    writeln!(
        out,
        "{}",
        json!({"type":"summary","samples":count,"peak_rss_kib":peak,"rss_delta_kib":last.0 as i128-rss as i128,"journal_delta_bytes":last.1 as i128-bytes as i128})
    )?;
    Ok(())
}
