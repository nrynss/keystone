//! Every integration test, in one binary.
//!
//! Each file under `tests/` used to be its own test binary, and each statically linked ONNX
//! Runtime and the whole crate: linking them dominated the test build and filled `target/`.
//! Now each former file is a module here, and Cargo builds one binary (`autotests = false` and
//! the single `[[test]]` in `Cargo.toml`). Run one module with a filter:
//!
//! ```sh
//! cargo test --test it graph_model::
//! cargo test --test it embed:: -- --ignored   # the real-model test
//! ```
//!
//! All tests share one process and its thread pool, so a test must not touch process-wide
//! state (environment variables, the current directory, a global logger, a fixed port):
//! each uses its own temporary directory and binds port 0.

mod common;

mod backup;
mod bench;
mod concept_graph;
mod dashboard;
mod dashboard_perf;
mod embed;
mod export;
mod grading;
mod graph_model;
mod guards;
mod mastery;
mod mcp;
mod mcp_http;
mod mcp_public;
mod mcp_stdio;
mod recall;
mod simulate;
mod store;
mod store_quota;
mod study;
mod subjects;

/// With `autotests = false`, Cargo would silently skip a new top-level `tests/*.rs` file: every
/// test belongs in a module of this binary.
#[test]
fn every_test_file_is_a_module_of_this_binary() {
    let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut top: Vec<String> = std::fs::read_dir(&tests)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    top.sort();
    assert_eq!(top, ["it"], "tests/ should hold only tests/it/");

    let main = std::fs::read_to_string(tests.join("it/main.rs")).unwrap();
    for e in std::fs::read_dir(tests.join("it")).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        let Some(module) = name.strip_suffix(".rs") else {
            panic!("tests/it/{name}: expected only .rs files");
        };
        if module != "main" {
            assert!(
                main.contains(&format!("\nmod {module};\n")),
                "tests/it/{name} is not declared in tests/it/main.rs"
            );
        }
    }
}
