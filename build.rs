//! Chooses the directory the dashboard embeds (`KEYSTONE_WEB_DIR`).
//!
//! `web/build/` is the output of `npm run build` in `web/`. If it holds an `index.html`, that is
//! embedded. Otherwise a one-file stub that says how to build the page is written to `OUT_DIR`
//! and embedded instead, so `cargo build` and `cargo test` work on a machine without Node.

use std::path::{Path, PathBuf};

const STUB: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Keystone dashboard</title></head><body><main><h1>Keystone dashboard not built</h1>\
<p>This binary was built without the page. Run <code>npm ci &amp;&amp; npm run build</code> in \
<code>web/</code>, then rebuild with <code>cargo build</code>. The JSON API under \
<code>/api/</code> works without it.</p></main></body></html>";

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let web = manifest.join("web");
    let built = web.join("build");
    println!("cargo::rerun-if-changed=build.rs");
    if built.exists() {
        watch_tree(&manifest, &built);
    } else if web.exists() {
        // Watching `web/` non-recursively avoids `web/node_modules` and avoids pointing Cargo at a
        // nonexistent `web/build` path (which Cargo treats as always dirty), while still rerunning
        // as soon as `npm run build` creates `web/build`.
        println!("cargo::rerun-if-changed=web");
    }

    let dir = if built.join("index.html").is_file() {
        built
    } else {
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            println!(
                "cargo::warning=building release without web/build/index.html; embedding placeholder dashboard page (run `cd web && npm ci && npm run build` first)"
            );
        }
        let stub = PathBuf::from(std::env::var_os("OUT_DIR").expect("out dir")).join("web-stub");
        std::fs::create_dir_all(&stub).expect("create stub dir");
        let index = stub.join("index.html");
        if std::fs::read_to_string(&index).ok().as_deref() != Some(STUB) {
            std::fs::write(&index, STUB).expect("write stub page");
        }
        stub
    };
    println!("cargo::rustc-env=KEYSTONE_WEB_DIR={}", dir.display());
    commit(&manifest);
}

/// Sets `KEYSTONE_COMMIT`, which `/healthz` reports in public mode: the `KEYSTONE_COMMIT`
/// environment variable at build time if set (a container build has no `.git`), else
/// `git rev-parse HEAD`, else `unknown`. Reruns when HEAD moves.
fn commit(manifest: &Path) {
    println!("cargo::rerun-if-env-changed=KEYSTONE_COMMIT");
    let from_env = std::env::var("KEYSTONE_COMMIT")
        .ok()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(manifest)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let commit = from_env.or_else(|| {
        // HEAD and its reflog change on every commit and checkout (in a worktree too).
        for path in ["HEAD", "logs/HEAD"] {
            if let Some(p) = git(&["rev-parse", "--git-path", path]) {
                let p = manifest.join(p);
                if p.exists() {
                    println!("cargo::rerun-if-changed={}", p.display());
                }
            }
        }
        git(&["rev-parse", "HEAD"])
    });
    let commit = commit
        .filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo::rustc-env=KEYSTONE_COMMIT={commit}");
}

fn watch_tree(manifest: &Path, dir: &Path) {
    let rel = dir.strip_prefix(manifest).unwrap_or(dir);
    println!("cargo::rerun-if-changed={}", rel.display());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            watch_tree(manifest, &path);
        } else {
            let rel = path.strip_prefix(manifest).unwrap_or(&path);
            println!("cargo::rerun-if-changed={}", rel.display());
        }
    }
}
