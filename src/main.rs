#![forbid(unsafe_code)]
//! SigmaOS-differential-backup — CLI over full+diff snapshots.
//!
//! Commands:
//!   full <src> [store] [--exclude PAT]...    full snapshot
//!   diff <src> [store] [--exclude PAT]...    diff vs latest full
//!   list [full|diff] [store]                 list snapshots
//!   info <kind> <store> <snap>               snapshot summary
//!   restore <kind> <store> <snap> <dest>     restore snapshot
//!   verify <kind> <store> <snap>             verify payloads
//!   prune <kind> <store> <snap>              delete snapshot
//!
//! Defaults: store = $SIGMAOS_DIFF_STORE or
//! ~/.local/share/sigmaos/differential-backup.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use differential_backup::{
    default_store, info, list_snapshots, prune, restore, run_backup, verify,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-diff-backup: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-diff-backup <full|diff|list|info|restore|verify|prune> ...");
    ExitCode::from(2)
}

/// Parse trailing args: optional store path + --exclude patterns.
/// `pos` indexes into args for the first positional after command args.
fn parse_rest(args: &[String], pos: usize) -> (PathBuf, Vec<String>) {
    let mut store = None;
    let mut excludes = Vec::new();
    let mut i = pos;
    while i < args.len() {
        let a = &args[i];
        if let Some(v) = a.strip_prefix("--exclude=") {
            excludes.push(v.to_string());
            i += 1;
        } else if a == "--exclude" {
            if let Some(v) = args.get(i + 1) {
                excludes.push(v.clone());
                i += 2;
            } else {
                i += 1;
            }
        } else if !a.starts_with("--") && store.is_none() {
            store = Some(PathBuf::from(a));
            i += 1;
        } else {
            i += 1;
        }
    }
    (store.unwrap_or_else(default_store), excludes)
}

fn kind_arg(s: Option<&String>) -> Result<&'static str, String> {
    match s.map(|x| x.as_str()) {
        Some("full") | None => Ok("full"),
        Some("diff") => Ok("diff"),
        Some(other) => Err(format!("kind must be full|diff, got {other}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "full" | "diff" => {
            let kind = cmd.as_str();
            let Some(src) = args.get(1) else {
                return usage();
            };
            let (store, excludes) = parse_rest(&args, 2);
            match run_backup(Path::new(src), &store, kind, &excludes) {
                Ok((k, snap)) => {
                    println!("{k} {snap}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("backup failed: {e}")),
            }
        }
        "list" => {
            // list [all|full|diff] [store]
            let (kinds, rest_start): (Vec<&'static str>, usize) =
                match args.get(1).map(|s| s.as_str()) {
                    Some("all") => (vec!["full", "diff"], 2),
                    Some("full") => (vec!["full"], 2),
                    Some("diff") => (vec!["diff"], 2),
                    _ => (vec!["full", "diff"], 1),
                };
            let (store, _) = parse_rest(&args, rest_start);
            for k in kinds {
                match list_snapshots(&store, k) {
                    Ok(snaps) => {
                        for s in snaps {
                            println!("{k} {s}");
                        }
                    }
                    Err(e) => return fail(format!("cannot list {k}: {e}")),
                }
            }
            ExitCode::SUCCESS
        }
        "info" | "verify" | "restore" | "prune" => {
            // <cmd> <kind> <store> <snap> [dest]
            let Some(kind_s) = args.get(1) else {
                return usage();
            };
            let kind = match kind_arg(Some(kind_s)) {
                Ok(k) => k,
                Err(e) => return fail(e),
            };
            let Some(store_s) = args.get(2) else {
                return usage();
            };
            let store = PathBuf::from(store_s);
            let Some(snap) = args.get(3) else {
                return usage();
            };
            match cmd.as_str() {
                "info" => match info(&store, kind, snap) {
                    Ok((files, bytes)) => {
                        println!("{kind}/{snap}: {files} files, {bytes} payload bytes");
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("info failed: {e}")),
                },
                "verify" => match verify(&store, kind, snap) {
                    Ok((ok, bad)) => {
                        println!("{ok} ok, {bad} missing/corrupt");
                        if bad == 0 {
                            ExitCode::SUCCESS
                        } else {
                            ExitCode::from(1)
                        }
                    }
                    Err(e) => fail(format!("verify failed: {e}")),
                },
                "restore" => {
                    let Some(dest) = args.get(4) else {
                        return usage();
                    };
                    match restore(&store, kind, snap, Path::new(dest)) {
                        Ok(n) => {
                            println!("restored {n} files -> {dest}");
                            ExitCode::SUCCESS
                        }
                        Err(e) => fail(format!("restore failed: {e}")),
                    }
                }
                "prune" => match prune(&store, kind, snap) {
                    Ok(freed) => {
                        println!("pruned {kind}/{snap}, ~{freed} bytes freed");
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("prune failed: {e}")),
                },
                _ => unreachable!(),
            }
        }
        _ => usage(),
    }
}
