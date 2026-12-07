//! `keystone` binary. `keystone serve` runs the dashboard; more commands arrive with later tasks
//! (simulate, bench).

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use keystone::dashboard::{self, ChangeFeed};
use keystone::schema::StoreConfig;
use keystone::simulate::{self, SimConfig};
use keystone::store::StoreManager;

const USAGE: &str = "usage: keystone [serve [--data DIR] [--addr 127.0.0.1:7878] [--capacity N]]\n       keystone simulate --out PATH [--seed N] [--days D] [--timezone TZ]";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--version") => {
            println!("keystone {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("serve") => match serve(&args[1..]).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("keystone serve: {e}");
                ExitCode::FAILURE
            }
        },
        Some("simulate") => match simulate(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("keystone simulate: {e}");
                ExitCode::FAILURE
            }
        },
        Some(_) => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// `keystone simulate`: replays a seeded study history into a new `.rl` file and prints a summary.
fn simulate(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = SimConfig::default();
    let mut out: Option<String> = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--seed" => cfg.seed = value()?.parse()?,
            "--days" => cfg.days = value()?.parse()?,
            "--timezone" => cfg.timezone = value()?.clone(),
            "--out" => out = Some(value()?.clone()),
            _ => return Err(USAGE.into()),
        }
    }
    let out = out.ok_or("--out PATH is required")?;
    let (report, summary) = simulate::create(Path::new(&out), &cfg)?;
    println!(
        "simulated seed {}, {} days ({} study days), timezone {}, into {out}",
        cfg.seed, cfg.days, report.sessions, cfg.timezone
    );
    println!("{summary}");
    Ok(())
}

async fn serve(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut data = "data".to_string();
    let mut addr: SocketAddr = "127.0.0.1:7878".parse()?;
    let mut capacity = 64usize;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--data" => data = value()?.clone(),
            "--addr" => addr = value()?.parse()?,
            "--capacity" => capacity = value()?.parse()?,
            _ => return Err(USAGE.into()),
        }
    }
    if !addr.ip().is_loopback() {
        return Err(
            format!("{addr} is not a loopback address: the dashboard has no sign-in").into(),
        );
    }
    let manager = Arc::new(StoreManager::new(&data, capacity, StoreConfig::default())?);
    let feed = ChangeFeed::new();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!(
        "dashboard on http://{} (data: {data})",
        listener.local_addr()?
    );
    let result = dashboard::serve(listener, manager.clone(), feed, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await;
    manager.shutdown()?;
    Ok(result?)
}
