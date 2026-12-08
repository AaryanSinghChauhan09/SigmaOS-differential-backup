#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-differential-backup: full + differential snapshots.
//!
//! Unlike incremental backups (each run diffs vs the previous run), a
//! differential run diffs against the newest FULL snapshot. Restore
//! walks the differential manifest: rows point at either the full
//! snapshot (`full:<name>`) or the diff snapshot (`diff:<name>`) that
//! holds the payload.
//!
//! Store layout:
//! ```text
//! <store>/full/<ts>/{files/,MANIFEST.tsv}
//! <store>/diff/<ts>/{files/,MANIFEST.tsv}
//! <store>/latest-full      — name of newest full snapshot
//! ```
//!
//! Env overrides: `SIGMAOS_DIFF_NOW`, `SIGMAOS_DIFF_STORE`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Default store dir.
pub fn default_store() -> PathBuf {
    std::env::var("SIGMAOS_DIFF_STORE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".local/share/sigmaos/differential-backup"))
                .unwrap_or_else(|_| PathBuf::from("/tmp/sigmaos-diff-backup"))
        })
}

fn kind_dir(store: &Path, kind: &str) -> PathBuf {
    store.join(kind)
}

fn latest_full_path(store: &Path) -> PathBuf {
    store.join("latest-full")
}

// ---------- timestamp (same civil algorithm) ----------

pub fn timestamp() -> String {
    if let Ok(t) = std::env::var("SIGMAOS_DIFF_NOW") {
        return t;
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    civil(secs)
}

fn civil(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!("{yr:04}{mo:02}{d:02}-{h:02}{m:02}{s:02}")
}

// ---------- scan ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub relpath: String,
    pub size: u64,
    pub mtime: String,
}

fn mtime_string(md: &fs::Metadata) -> String {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| format!("{}.{:09}", d.as_secs(), d.subsec_nanos()))
        .unwrap_or_else(|| "0.000000000".to_string())
}

pub fn scan(src: &Path, excludes: &[String]) -> io::Result<Vec<FileEntry>> {
    let mut out = Vec::new();
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir)?.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                let Ok(rel) = p.strip_prefix(src) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if excludes.iter().any(|ex| rel.contains(ex.as_str())) {
                    continue;
                }
                let Ok(md) = fs::metadata(&p) else { continue };
                out.push(FileEntry {
                    relpath: rel,
                    size: md.len(),
                    mtime: mtime_string(&md),
                });
            }
        }
    }
    out.sort_by(|a, b| a.relpath.cmp(&b.relpath));
    Ok(out)
}

// ---------- manifest ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestRow {
    pub relpath: String,
    pub size: u64,
    pub mtime: String,
    /// `full:<name>` or `diff:<name>` — snapshot holding the payload.
    pub origin: String,
}

pub fn parse_manifest(text: &str) -> Vec<ManifestRow> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some(ManifestRow {
                relpath: it.next()?.to_string(),
                size: it.next()?.parse().ok()?,
                mtime: it.next()?.to_string(),
                origin: it.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

pub fn render_manifest(rows: &[ManifestRow]) -> String {
    let mut s = String::new();
    for r in rows {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            r.relpath, r.size, r.mtime, r.origin
        ));
    }
    s
}

pub fn manifest_path(store: &Path, kind: &str, snap: &str) -> PathBuf {
    kind_dir(store, kind).join(snap).join("MANIFEST.tsv")
}

pub fn payload_dir(store: &Path, kind: &str, snap: &str) -> PathBuf {
    kind_dir(store, kind).join(snap).join("files")
}

pub fn load_manifest(store: &Path, kind: &str, snap: &str) -> io::Result<Vec<ManifestRow>> {
    Ok(parse_manifest(&fs::read_to_string(manifest_path(
        store, kind, snap,
    ))?))
}

/// List snapshot names of a kind, sorted.
pub fn list_snapshots(store: &Path, kind: &str) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    match fs::read_dir(kind_dir(store, kind)) {
        Ok(entries) => {
            for e in entries.flatten() {
                if e.path().join("MANIFEST.tsv").exists() {
                    if let Some(n) = e.file_name().to_str() {
                        names.push(n.to_string());
                    }
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    names.sort();
    Ok(names)
}

/// Newest full snapshot name.
pub fn latest_full(store: &Path) -> io::Result<Option<String>> {
    Ok(list_snapshots(store, "full")?.last().cloned())
}

fn store_payload(store: &Path, kind: &str, snap: &str, src: &Path, rel: &str) -> io::Result<()> {
    let dst = payload_dir(store, kind, snap).join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src.join(rel), &dst)?;
    Ok(())
}

fn safe_relpath(rel: &str) -> bool {
    !rel.is_empty() && !rel.starts_with('/') && !rel.split('/').any(|c| c == ".." || c.is_empty())
}

/// Run a backup. `kind` is "full" or "diff".
///
/// - full: stores everything, updates latest-full.
/// - diff: diffs vs latest full; requires one to exist.
///
/// Returns (kind, snapshot name).
pub fn run_backup(
    src: &Path,
    store: &Path,
    kind: &str,
    excludes: &[String],
) -> io::Result<(String, String)> {
    if kind != "full" && kind != "diff" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "kind must be full|diff",
        ));
    }
    let entries = scan(src, excludes)?;
    // baseline: full runs have none; diff runs use latest full
    let (baseline_snap, baseline_rows) = if kind == "diff" {
        let Some(fsnap) = latest_full(store)? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no full snapshot — run `full` first",
            ));
        };
        (Some(fsnap.clone()), load_manifest(store, "full", &fsnap)?)
    } else {
        (None, Vec::new())
    };
    let prev_map: HashMap<&str, &ManifestRow> = baseline_rows
        .iter()
        .map(|r| (r.relpath.as_str(), r))
        .collect();

    let snap = timestamp();
    let snap_dir = kind_dir(store, kind).join(&snap);
    if snap_dir.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{kind} snapshot {snap} already exists"),
        ));
    }
    fs::create_dir_all(payload_dir(store, kind, &snap))?;

    let mut rows = Vec::with_capacity(entries.len());
    let mut stored = 0usize;
    for e in &entries {
        let unchanged = baseline_snap.is_some()
            && prev_map
                .get(e.relpath.as_str())
                .is_some_and(|p| p.size == e.size && p.mtime == e.mtime);
        if unchanged {
            rows.push(ManifestRow {
                relpath: e.relpath.clone(),
                size: e.size,
                mtime: e.mtime.clone(),
                origin: format!("full:{}", baseline_snap.as_deref().unwrap_or("")),
            });
        } else {
            store_payload(store, kind, &snap, src, &e.relpath)?;
            stored += 1;
            rows.push(ManifestRow {
                relpath: e.relpath.clone(),
                size: e.size,
                mtime: e.mtime.clone(),
                origin: format!("{kind}:{snap}"),
            });
        }
    }
    fs::write(manifest_path(store, kind, &snap), render_manifest(&rows))?;
    if kind == "full" {
        fs::write(latest_full_path(store), format!("{snap}\n"))?;
    }
    eprintln!(
        "{kind} {snap}: {} files, {} stored, {} carried",
        entries.len(),
        stored,
        entries.len() - stored
    );
    Ok((kind.to_string(), snap))
}

/// Resolve the payload path for a manifest row.
pub fn payload_path(store: &Path, kind: &str, snap: &str, relpath: &str) -> Option<PathBuf> {
    if !safe_relpath(relpath) {
        return None;
    }
    let rows = load_manifest(store, kind, snap).ok()?;
    let row = rows.iter().find(|r| r.relpath == relpath)?;
    let (okind, osnap) = row.origin.split_once(':')?;
    let p = payload_dir(store, okind, osnap).join(relpath);
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

/// Restore a snapshot (full or diff) into `dest`.
pub fn restore(store: &Path, kind: &str, snap: &str, dest: &Path) -> io::Result<usize> {
    let rows = load_manifest(store, kind, snap)?;
    fs::create_dir_all(dest)?;
    let mut n = 0;
    for r in &rows {
        let Some(payload) = payload_path(store, kind, snap, &r.relpath) else {
            return Err(io::Error::other(format!(
                "missing payload for {}",
                r.relpath
            )));
        };
        let out = dest.join(&r.relpath);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&payload, &out)?;
        n += 1;
    }
    Ok(n)
}

/// Verify all payloads of a snapshot exist with correct sizes.
pub fn verify(store: &Path, kind: &str, snap: &str) -> io::Result<(usize, usize)> {
    let rows = load_manifest(store, kind, snap)?;
    let mut ok = 0;
    let mut bad = 0;
    for r in &rows {
        match payload_path(store, kind, snap, &r.relpath) {
            Some(p) if fs::metadata(&p).map(|m| m.len() == r.size).unwrap_or(false) => ok += 1,
            _ => bad += 1,
        }
    }
    Ok((ok, bad))
}

/// Snapshot summary.
pub fn info(store: &Path, kind: &str, snap: &str) -> io::Result<(usize, u64)> {
    let rows = load_manifest(store, kind, snap)?;
    let mut bytes = 0u64;
    let mut stack = vec![payload_dir(store, kind, snap)];
    while let Some(d) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&d) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(md) = fs::metadata(&p) {
                    bytes += md.len();
                }
            }
        }
    }
    Ok((rows.len(), bytes))
}

/// Delete a snapshot and payloads no other manifest references.
pub fn prune(store: &Path, kind: &str, snap: &str) -> io::Result<usize> {
    let snaps = list_snapshots(store, kind)?;
    if !snaps.iter().any(|s| s == snap) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "snapshot not found",
        ));
    }
    // refs used by other snapshots of BOTH kinds (cross-kind refs exist:
    // diff rows point at full: payloads)
    let mut used: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for k in ["full", "diff"] {
        for other in list_snapshots(store, k)? {
            if k == kind && other == snap {
                continue;
            }
            if let Ok(rows) = load_manifest(store, k, &other) {
                for r in rows {
                    used.insert((r.relpath.clone(), r.origin.clone()));
                }
            }
        }
    }
    let rows = load_manifest(store, kind, snap)?;
    let mut freed = 0usize;
    for r in &rows {
        if used.contains(&(r.relpath.clone(), r.origin.clone())) {
            continue;
        }
        if let Some((okind, osnap)) = r.origin.split_once(':') {
            let p = payload_dir(store, okind, osnap).join(&r.relpath);
            if p.exists() {
                freed += fs::metadata(&p).map(|m| m.len() as usize).unwrap_or(0);
                let _ = fs::remove_file(&p);
            }
        }
    }
    let snap_dir = kind_dir(store, kind).join(snap);
    let _ = fs::remove_file(manifest_path(store, kind, snap));
    fn clean_empty(dir: &Path) {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    clean_empty(&p);
                }
            }
        }
        let _ = fs::remove_dir(dir);
    }
    clean_empty(&snap_dir.join("files"));
    let _ = fs::remove_dir(&snap_dir);
    if kind == "full"
        && fs::read_to_string(latest_full_path(store))
            .map(|s| s.trim() == snap)
            .unwrap_or(false)
    {
        if let Some(newest) = list_snapshots(store, "full")?.last().cloned() {
            fs::write(latest_full_path(store), format!("{newest}\n"))?;
        } else {
            let _ = fs::remove_file(latest_full_path(store));
        }
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn tmpdir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("sigmaos-diff-test-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn manifest_roundtrip() {
        let rows = vec![ManifestRow {
            relpath: "a".into(),
            size: 1,
            mtime: "1.0".into(),
            origin: "full:20240101-000000".into(),
        }];
        assert_eq!(parse_manifest(&render_manifest(&rows)), rows);
    }

    #[test]
    fn full_then_diff_e2e() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("e2e");
        let src = root.join("src");
        let store = root.join("store");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), "A").unwrap();
        fs::write(src.join("b.txt"), "B").unwrap();

        std::env::set_var("SIGMAOS_DIFF_NOW", "20240101-000000");
        let (k, f) = run_backup(&src, &store, "full", &[]).unwrap();
        assert_eq!(k, "full");
        assert_eq!(f, "20240101-000000");

        // diff requires changes vs FULL — make two changes, run diff,
        // then change again and run another diff (still vs same full)
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(src.join("a.txt"), "A2").unwrap();
        fs::remove_file(src.join("b.txt")).unwrap();
        fs::write(src.join("c.txt"), "C").unwrap();

        std::env::set_var("SIGMAOS_DIFF_NOW", "20240101-010000");
        let (k2, d1) = run_backup(&src, &store, "diff", &[]).unwrap();
        assert_eq!(k2, "diff");

        // second diff after more churn — still diffs vs the FULL
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(src.join("c.txt"), "C2").unwrap();
        fs::write(src.join("d.txt"), "D").unwrap();
        std::env::set_var("SIGMAOS_DIFF_NOW", "20240101-020000");
        let (_, d2) = run_backup(&src, &store, "diff", &[]).unwrap();

        // d2 manifest: a.txt→full? a.txt changed AFTER full? No — a.txt
        // was changed before d1, so vs full it's "changed" → stored in d2
        // only if d2 stores it. d2 diffs vs full: a.txt differs from full
        // → stored in d2. b.txt absent (deleted). c.txt differs → d2.
        // d.txt new → d2.
        let rows = load_manifest(&store, "diff", &d2).unwrap();
        assert_eq!(rows.len(), 3); // a.txt, c.txt, d.txt
        assert!(rows.iter().all(|r| r.origin == format!("diff:{d2}")));

        // restore d2 → current tree
        let out = root.join("out");
        restore(&store, "diff", &d2, &out).unwrap();
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "A2");
        assert_eq!(fs::read_to_string(out.join("c.txt")).unwrap(), "C2");
        assert_eq!(fs::read_to_string(out.join("d.txt")).unwrap(), "D");
        assert!(!out.join("b.txt").exists());

        // restore full → original tree
        let outf = root.join("outf");
        restore(&store, "full", &f, &outf).unwrap();
        assert_eq!(fs::read_to_string(outf.join("a.txt")).unwrap(), "A");
        assert_eq!(fs::read_to_string(outf.join("b.txt")).unwrap(), "B");
        assert!(!outf.join("c.txt").exists());

        // d1 also restores correctly (its own changed set vs full)
        let out1 = root.join("out1");
        restore(&store, "diff", &d1, &out1).unwrap();
        assert_eq!(fs::read_to_string(out1.join("a.txt")).unwrap(), "A2");
        assert_eq!(fs::read_to_string(out1.join("c.txt")).unwrap(), "C");
        assert!(!out1.join("d.txt").exists());

        let (ok, bad) = verify(&store, "diff", &d2).unwrap();
        assert_eq!((ok, bad), (3, 0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_requires_full() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("nofull");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("x"), "x").unwrap();
        let err = run_backup(&src, &root.join("store"), "diff", &[]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn carried_rows_point_at_full() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("carry");
        let src = root.join("src");
        let store = root.join("store");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("stable.txt"), "same").unwrap();
        std::env::set_var("SIGMAOS_DIFF_NOW", "20240101-000000");
        let (_, f) = run_backup(&src, &store, "full", &[]).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(src.join("changed.txt"), "new").unwrap();
        std::env::set_var("SIGMAOS_DIFF_NOW", "20240101-010000");
        let (_, d) = run_backup(&src, &store, "diff", &[]).unwrap();
        let rows = load_manifest(&store, "diff", &d).unwrap();
        let stable = rows.iter().find(|r| r.relpath == "stable.txt").unwrap();
        assert_eq!(stable.origin, format!("full:{f}"));
        let changed = rows.iter().find(|r| r.relpath == "changed.txt").unwrap();
        assert_eq!(changed.origin, format!("diff:{d}"));
        let _ = fs::remove_dir_all(&root);
    }
}
