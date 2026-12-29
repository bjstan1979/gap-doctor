use super::*;
use serde::Deserialize;
use std::{collections::HashSet, io::Read};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Cancelled,
    Interrupted,
    Failed,
    BudgetExhausted,
}
#[derive(Deserialize)]
pub struct Call {
    #[serde(default)]
    pub name: String,
    pub id: String,
    pub arguments: String,
}
#[derive(Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum ChatMessage {
    User {
        #[serde(default)]
        content: String,
    },
    Assistant {
        #[serde(default)]
        content: String,
        #[serde(default)]
        tool_calls: Vec<Call>,
    },
    Tool {
        tool_call_id: String,
        process: Option<Value>,
        tool_name: String,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionPayload {
    Run {
        turn_id: Option<String>,
        status: RunStatus,
        model: String,
        provider: String,
        telemetry: Option<Value>,
    },
    Message {
        message: ChatMessage,
    },
    TurnBudget {
        budget: Value,
    },
    Compaction {
        summary: Option<String>,
        kept_from_index: Option<usize>,
    },
    AutoVerify {
        is_error: bool,
    },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
struct Batch {
    first: u64,
    index: usize,
    count: usize,
}
#[derive(Deserialize)]
pub struct Entry {
    pub timestamp: Option<String>,
    #[serde(skip)]
    pub end_offset: usize,
    id: String,
    _batch: Option<Batch>,
    #[serde(flatten)]
    pub payload: SessionPayload,
}

// Ignore only incomplete tails. A broken interior batch invalidates the evidence.
pub fn read(path: &Path) -> Result<(Vec<Entry>, bool, Vec<u8>)> {
    const MAX: u64 = 64 * 1024 * 1024;
    let mut bytes = vec![];
    fs::File::open(path)?
        .take(MAX + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX, "session exceeds 64 MiB");
    let mut ids = HashSet::new();
    let mut entries = Vec::new();
    let mut pending = None;
    let mut torn = false;
    let mut offset = 0;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        offset += line.len();
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let mut e: Entry = match serde_json::from_slice(line) {
            Ok(e) => e,
            Err(_)
                if !line.ends_with(b"\n")
                    && serde_json::from_slice::<serde::de::IgnoredAny>(line)
                        .is_err_and(|e| e.is_eof()) =>
            {
                torn = true;
                break;
            }
            Err(err) => return Err(err.into()),
        };
        e.end_offset = offset;
        ensure!(ids.insert(e.id.clone()), "duplicate row");
        if let Some(m) = &e._batch {
            let (first, count, base) = *pending.get_or_insert((m.first, m.count, entries.len()));
            ensure!(
                count >= 2
                    && m.count == count
                    && m.first == first
                    && m.index == entries.len() - base
                    && m.index < count
                    && first
                        .checked_add(m.index as u64)
                        .is_some_and(|id| e.id == format!("e_{id}")),
                "invalid batch"
            );
            if m.index + 1 == count {
                pending = None
            }
        } else {
            ensure!(pending.is_none(), "broken batch")
        }
        entries.push(e);
    }
    if let Some((_, _, base)) = pending {
        entries.truncate(base);
        torn = true
    }
    use sha2::Digest;
    Ok((entries, torn, sha2::Sha256::digest(&bytes).to_vec()))
}

pub fn list(root: &Path) -> Result<Vec<PathBuf>> {
    let root = root.join("sessions");
    if !root.try_exists()? {
        return Ok(vec![]);
    }
    let mut files = Vec::new();
    for dir in fs::read_dir(root)? {
        let dir = dir?;
        if !dir.file_type()?.is_dir() {
            continue;
        }
        for item in fs::read_dir(dir.path())? {
            let item = item?;
            let path = item.path();
            if path.extension().is_some_and(|s| s == "jsonl") && item.file_type()?.is_file() {
                files.push((item.metadata()?.modified()?, path));
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files.into_iter().map(|x| x.1).collect())
}
