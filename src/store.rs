use super::*;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

// Journal identity is workspace-qualified. Neither keys nor fingerprints enter model packets.
pub type Reviews = HashMap<Vec<u8>, (String, Vec<u8>)>;
pub type Source = (Vec<u8>, Vec<u8>);
pub fn key(path: &Path) -> Vec<u8> {
    Sha256::digest(
        path.canonicalize()
            .as_deref()
            .unwrap_or(path)
            .as_os_str()
            .as_encoded_bytes(),
    )
    .to_vec()
}

impl App {
    pub fn db_path(&self) -> PathBuf {
        self.home.join("doctor.sqlite3")
    }
    pub fn db(&self) -> Result<Connection> {
        fs::create_dir_all(&self.home)?;
        let path = self.db_path();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if !path.try_exists()? {
                match fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&path)
                {
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA foreign_keys=ON;
 CREATE TABLE IF NOT EXISTS reports(id TEXT PRIMARY KEY, model TEXT, markdown TEXT, sessions INTEGER NOT NULL, payload BLOB NOT NULL);
 CREATE TABLE IF NOT EXISTS sources(report TEXT REFERENCES reports(id) ON DELETE CASCADE, session_key BLOB NOT NULL, digest BLOB NOT NULL, PRIMARY KEY(report,session_key));
 CREATE INDEX IF NOT EXISTS by_session ON sources(session_key,report DESC);")?;
        Ok(db)
    }
    pub fn is_current(&self, id: &str) -> Result<bool> {
        use std::io::Read;
        let db = self.db()?;
        let mut expected = db
            .prepare("SELECT session_key,digest FROM sources WHERE report=?1")?
            .query_map([id], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        if expected.is_empty() {
            return Ok(false);
        }
        for p in journal::list(&self.gap)? {
            if let Some(digest) = expected.remove(&key(&p)) {
                let mut hash = Sha256::new();
                if fs::File::open(p)
                    .and_then(|f| std::io::copy(&mut f.take(64 * 1024 * 1024 + 1), &mut hash))
                    .is_err()
                    || hash.finalize()[..] != digest[..]
                {
                    return Ok(false);
                }
            }
        }
        Ok(expected.is_empty())
    }
    pub fn reviews(&self) -> Result<Reviews> {
        let db = self.db()?;
        let mut out = HashMap::new();
        let mut q=db.prepare("SELECT session_key,report,digest FROM sources JOIN reports ON id=report WHERE markdown IS NOT NULL ORDER BY sessions=1 DESC,id DESC")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            out.entry(r.get(0)?).or_insert((r.get(1)?, r.get(2)?));
        }
        Ok(out)
    }
    pub fn import_legacy(&self) -> Result<()> {
        let mut db = self.db()?;
        let dir = self.home.join("reports");
        if !dir.try_exists()? {
            return Ok(());
        }
        for f in fs::read_dir(dir)? {
            let f = f?;
            let path = f.path();
            if !f.file_type()?.is_file() || path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| Uuid::parse_str(s).is_ok())
            else {
                continue;
            };
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM reports WHERE id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            let Ok(v) = serde_json::from_reader::<_, Value>(fs::File::open(&path)?) else {
                continue;
            };
            if v["id"] != id || !v["timeline"].is_array() {
                continue;
            }
            let mut matches = vec![];
            if v["review"]["diagnosis"].is_string()
                && v["overview"]["sessions"]
                    .as_array()
                    .is_some_and(|s| s.len() == 1)
                && v["timeline"].as_array().is_some_and(|r| !r.is_empty())
            {
                for p in journal::list(&self.gap)? {
                    if let Ok(d) = load(&[p])
                        && v["timeline"].as_array() == Some(&d.rows)
                        && v["overview"] == d.overview()
                    {
                        matches.extend(d.sources);
                        if matches.len() > 1 {
                            break;
                        }
                    }
                }
                if matches.len() != 1 {
                    matches.clear()
                }
            }
            insert(&mut db, &v, &matches)?;
        }
        Ok(())
    }
}
pub fn insert(db: &mut Connection, v: &Value, sources: &[Source]) -> Result<()> {
    let tx = db.transaction()?;
    let id = v["id"].as_str().context("missing report ID")?;
    let n = v["overview"]["sessions"].as_array().map_or(0, Vec::len);
    let markdown = v["review"]["diagnosis"]
        .as_str()
        .filter(|s| !s.trim().is_empty());
    let mut data = v.clone();
    if markdown.is_some() {
        data["review"].as_object_mut().unwrap().remove("diagnosis");
    }
    if tx.execute(
        "INSERT INTO reports VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO NOTHING",
        params![
            id,
            v["review"]["model"].as_str(),
            markdown,
            n,
            rmp_serde::to_vec(&data)?
        ],
    )? == 1
    {
        for (k, d) in sources {
            tx.execute("INSERT INTO sources VALUES(?1,?2,?3)", params![id, k, d])?;
        }
    }
    tx.commit()?;
    Ok(())
}
