//! Bounded synthetic workload over independent student stores.
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{mastery, schema::StoreConfig, simulate, store::StoreManager, study};

/// Run one serial next/submit pair per student, using a temporary directory under `parent`.
/// The parent is never deleted or modified except for creating that temporary directory.
pub fn run(parent: &Path, students: usize) -> Result<(), Box<dyn std::error::Error>> {
    if students == 0 || students > 100_000 {
        return Err("--students must be between 1 and 100000".into());
    }
    let dir = tempfile::Builder::new()
        .prefix("keystone-bench-")
        .tempdir_in(parent)?;
    let template = dir.path().join("template.rl");
    let config = simulate::SimConfig {
        days: 1,
        seed: 1,
        ..Default::default()
    };
    let (report, _) = simulate::create(&template, &config)?;
    assert!(
        report.sessions > 0,
        "benchmark fixture must include a study session"
    );
    let data = dir.path().join("students");
    std::fs::create_dir(&data)?;
    for i in 0..students {
        std::fs::copy(&template, data.join(format!("student-{i}.rl")))?;
    }
    let manager = StoreManager::new(&data, 64, StoreConfig::default())?;
    let curriculum = simulate::curriculum();
    let mut next = Vec::with_capacity(students);
    let mut submit = Vec::with_capacity(students);
    let start = Instant::now();
    for i in 0..students {
        let id = format!("student-{i}");
        let t = Instant::now();
        let items =
            manager.with_connection(&id, |conn| study::next_to_study(conn, &report.ended_at, 3))?;
        next.push(t.elapsed());
        let item = items
            .first()
            .ok_or("simulation returned no study suggestion")?;
        let question = curriculum
            .questions
            .iter()
            .find(|q| q.question.concept_id == item.id && !q.wrong.is_empty())
            .ok_or("suggested concept has no graded question")?;
        let answer = if i % 4 == 0 {
            &question.wrong[0]
        } else {
            &question.right
        };
        let t = Instant::now();
        manager.with_connection(&id, |conn| {
            mastery::submit_and_evaluate(
                conn,
                &question.question.id,
                "bench-answer",
                answer,
                &report.ended_at,
                "bench-change",
            )
        })?;
        submit.push(t.elapsed());
    }
    let elapsed = start.elapsed();
    println!(
        "students={students} pairs={} elapsed_s={:.3} pairs_per_s={:.2}",
        students,
        elapsed.as_secs_f64(),
        students as f64 / elapsed.as_secs_f64()
    );
    print_latency("next", &mut next);
    print_latency("submit", &mut submit);
    match peak_rss_kib() {
        Some(kib) => println!("peak_rss_kib={kib}"),
        None => println!("peak_rss_kib=unavailable (Linux /proc/self/status required)"),
    }
    manager.shutdown()?;
    Ok(())
}

fn print_latency(name: &str, values: &mut [Duration]) {
    values.sort_unstable();
    let percentile = |p: usize| values[(values.len() * p).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    println!(
        "{name}_ms p50={:.3} p95={:.3} p99={:.3}",
        percentile(50),
        percentile(95),
        percentile(99)
    );
}

fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmHWM:")?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

pub fn parse_args(args: &[String]) -> Result<(std::path::PathBuf, usize), String> {
    let mut parent = None;
    let mut students = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--data" if parent.is_none() => parent = Some(value.into()),
            "--students" if students.is_none() => {
                students = Some(value.parse::<usize>().map_err(|_| "invalid --students")?)
            }
            _ => return Err(format!("unknown or repeated argument {flag}")),
        }
    }
    let students = students.ok_or("--students is required")?;
    if !(1..=100_000).contains(&students) {
        return Err("--students must be between 1 and 100000".into());
    }
    Ok((parent.ok_or("--data is required")?, students))
}
