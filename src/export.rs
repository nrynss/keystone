//! Durable export of a guide without answer keys.
use crate::{Error, Result, queries};
use relate::{CloneOptions, Database};
use std::io::ErrorKind;
use std::path::{Path, absolute};

/// Export a copy with every AnswerKey node removed. The source is opened read-only by Relate's
/// clone path and is never modified. Destination publication is exclusive and never overwrites.
pub fn without_keys(source: impl AsRef<Path>, out: impl AsRef<Path>) -> Result<()> {
    let source = source.as_ref();
    let out = out.as_ref();
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if source.extension().is_none_or(|e| e != "rl") || out.extension().is_none_or(|e| e != "rl") {
        return Err(Error::InvalidExportPath);
    }
    if !source.is_file() {
        return Err(Error::ExportSourceMissing(source.display().to_string()));
    }
    if !parent.is_dir() {
        return Err(Error::OutputDirMissing(parent.display().to_string()));
    }
    match std::fs::symlink_metadata(out) {
        Ok(_) => return Err(Error::OutputExists(out.display().to_string())),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(source) => {
            return Err(Error::Io {
                path: out.display().to_string(),
                source,
            });
        }
    }

    let source = absolute(source).map_err(|error| Error::Io {
        path: source.display().to_string(),
        source: error,
    })?;
    let private = tempfile::tempdir_in(parent).map_err(|e| Error::Io {
        path: parent.display().to_string(),
        source: e,
    })?;
    let stage = private.path().join("working.rl");
    let src = source.to_str().ok_or(Error::InvalidExportPath)?;
    let stage_uri = stage.to_str().ok_or(Error::InvalidExportPath)?;
    Database::clone(src, stage_uri, CloneOptions::default())?;
    {
        let db = Database::open(stage_uri)?;
        let mut conn = db.connect()?;
        queries::EXPORT_REMOVE_KEYS.run_applied(&mut conn, Default::default())?;
        // Retired concepts left the copy with the keys; recount dependents over what remains so
        // the exported guide's stored counts match its (effective) graph from the first read.
        crate::graph::recompute_dependents(&mut conn)?;
        drop(conn);
        db.checkpoint_if_pending()?;
    }

    // A fresh bundle contains only the sanitized snapshot and an empty WAL. Publish it
    // after the clone succeeds, so readers cannot see a partially built destination.
    let snapshot = private.path().join("export.rl");
    Database::clone(
        stage_uri,
        snapshot.to_str().ok_or(Error::InvalidExportPath)?,
        CloneOptions::default(),
    )?;
    tempfile::TempPath::try_from_path(snapshot)
        .map_err(|source| Error::Io {
            path: out.display().to_string(),
            source,
        })?
        .persist_noclobber(out)
        .map_err(|error| {
            if error.error.kind() == ErrorKind::AlreadyExists {
                Error::OutputExists(out.display().to_string())
            } else {
                Error::Io {
                    path: out.display().to_string(),
                    source: error.error,
                }
            }
        })
}
