//! Chooses the directory the dashboard embeds (`KEYSTONE_WEB_DIR`).
//!
//! `web/build/` is the output of `npm run build` in `web/`. If it holds an `index.html`, that is
//! embedded. Otherwise a one-file stub that says how to build the page is written to `OUT_DIR`
//! and embedded instead, so `cargo build` and `cargo test` work on a machine without Node.

use std::path::PathBuf;

const STUB: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Keystone dashboard</title></head><body><main><h1>Keystone dashboard not built</h1>\
<p>This binary was built without the page. Run <code>npm ci &amp;&amp; npm run build</code> in \
<code>web/</code>, then rebuild with <code>cargo build</code>. The JSON API under \
<code>/api/</code> works without it.</p></main></body></html>";

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let built = manifest.join("web").join("build");
    println!("cargo:rerun-if-changed=web/build");
    println!("cargo:rerun-if-changed=build.rs");
    let dir = if built.join("index.html").is_file() {
        built
    } else {
        let stub = PathBuf::from(std::env::var_os("OUT_DIR").expect("out dir")).join("web-stub");
        std::fs::create_dir_all(&stub).expect("create stub dir");
        std::fs::write(stub.join("index.html"), STUB).expect("write stub page");
        stub
    };
    println!("cargo:rustc-env=KEYSTONE_WEB_DIR={}", dir.display());
}
