//! `keystone` binary. `keystone serve` runs the dashboard; `keystone serve --stdio` runs the MCP
//! server for one student on stdin/stdout with the dashboard beside it; `keystone serve --http`
//! runs MCP over streamable HTTP for every student (`/students/{student}/mcp`) with the dashboard
//! on the same port (or, with `--public-host`, hosted: OAuth sign-in through GitHub, MCP at
//! `/mcp`); `keystone simulate` replays a seeded study history.
//!
//! Logs go to stderr through a `tracing` subscriber (`RUST_LOG` filters them; default `info`),
//! never to stdout, which is the MCP channel under `--stdio`.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use keystone::dashboard::{self, ChangeFeed};
use keystone::mcp::auth::{Allowlist, ENV_OPERATOR, EmailConfig, GithubConfig, PublicConfig};
use keystone::mcp::stdio::{self, EmbedderChoice, StdioConfig};
use keystone::schema::StoreConfig;
use keystone::serve::{self as http_serve, HttpConfig};
use keystone::simulate;
use keystone::store::StoreManager;

const USAGE: &str = "usage: keystone serve [--data DIR] [--addr 127.0.0.1:7878] [--capacity N]\n       keystone serve --stdio --student ID [--data DIR] [--addr 127.0.0.1:7878 | --no-dashboard] [--embedder none|hash|bge] [--capacity N]\n       keystone serve --http [--data DIR] [--addr 127.0.0.1:7878] [--embedder none|hash|bge] [--capacity N] [--timezone TZ] [--max-sessions N] [--backup-dir DIR] [--backup-every 1d] [--backup-keep 14]\n       keystone serve --http --public-host HOST [--addr 0.0.0.0:7878] [--auth-store PATH] [--github-client-secret-file PATH] [--cimd-origin URL-PREFIX]... [--allow-github-id ID]... [--allow-github-login LOGIN]... [--allow-github-file PATH] [--email-from 'Name <address>'] [--allow-email ADDRESS|@DOMAIN]... [--operator STUDENT-ID] --client-ip-header NAME|none [--limit NAME=VALUE]... (and the --http options; GitHub app from KEYSTONE_GITHUB_CLIENT_ID and KEYSTONE_GITHUB_CLIENT_SECRET or _FILE; email sign-in from KEYSTONE_RESEND_API_KEY or _FILE with --email-from; allowlist also from KEYSTONE_ALLOW_GITHUB, KEYSTONE_ALLOW_GITHUB_FILE and KEYSTONE_ALLOW_EMAIL; client address header also from KEYSTONE_CLIENT_IP_HEADER; limits also from KEYSTONE_LIMITS, comma separated; operator also from KEYSTONE_OPERATOR)\n       keystone restore <snapshot-directory> <new-data-directory>\n       keystone bench --data DIR --students N\n       keystone simulate --out PATH [--seed N] [--days D] [--timezone TZ]\n       keystone export --without-keys <guide.rl> <out.rl>";

fn main() -> ExitCode {
    init_tracing();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--version") => {
            println!("keystone {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("serve") => {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("keystone serve: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let result = runtime.block_on(serve(&args[1..]));
            // A blocking stdin read cannot be cancelled: do not wait on it forever at exit.
            runtime.shutdown_timeout(Duration::from_secs(2));
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("keystone serve: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("bench") => {
            let result = keystone::bench::parse_args(&args[1..])
                .map_err(|e| e.into())
                .and_then(|(dir, n)| keystone::bench::run(&dir, n));
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("keystone bench: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("simulate") => match simulate(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("keystone simulate: {e}");
                ExitCode::FAILURE
            }
        },
        Some("restore") => match restore(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("keystone restore: {e}");
                ExitCode::FAILURE
            }
        },
        Some("export") => match export(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("keystone export: {e}");
                ExitCode::FAILURE
            }
        },
        Some(_) => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn restore(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if args.len() != 2 {
        return Err("usage: keystone restore <snapshot-directory> <new-data-directory>".into());
    }
    keystone::backup::restore(
        std::path::Path::new(&args[0]),
        std::path::Path::new(&args[1]),
    )
}

fn export(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() != 3 || args[0] != "--without-keys" {
        return Err("usage: keystone export --without-keys <guide.rl> <out.rl>".into());
    }
    keystone::export::without_keys(&args[1], &args[2])?;
    println!("exported guide without answer keys to {}", args[2]);
    Ok(())
}

/// Logs to stderr, filtered by `RUST_LOG` (default `info`). Stdout stays clean for MCP.
///
/// rmcp logs whole requests and responses at `debug` (answer keys in `submit_answer` results
/// included), so its target is capped at `info` unless `RUST_LOG` names `rmcp` explicitly:
/// `RUST_LOG=debug` does not dump keys, `RUST_LOG=debug,rmcp=debug` does, on purpose.
fn init_tracing() {
    let env = std::env::var("RUST_LOG").unwrap_or_default();
    let mut filter = tracing_subscriber::EnvFilter::try_new(if env.trim().is_empty() {
        "info"
    } else {
        env.as_str()
    })
    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if !env.contains("rmcp")
        && let Ok(cap) = "rmcp=info".parse()
    {
        filter = filter.add_directive(cap);
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

/// `keystone simulate`: replays a seeded study history into a new `.rl` file and prints a summary.
fn simulate(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (cfg, out) = simulate::parse_args(args).map_err(|e| format!("{e}\n{USAGE}"))?;
    let out = out.display().to_string();
    let (report, summary) = simulate::create(std::path::Path::new(&out), &cfg)?;
    println!(
        "simulated seed {}, {} days ({} study days), timezone {}, into {out}",
        cfg.seed, cfg.days, report.sessions, cfg.timezone
    );
    println!("{summary}");
    Ok(())
}

fn parse_backup_interval(s: &str) -> Result<Duration, Box<dyn std::error::Error + Send + Sync>> {
    let (n, unit) = s.split_at(s.len().checked_sub(1).ok_or("empty backup interval")?);
    let n: u64 = n.parse()?;
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err("backup interval must use s, m, h or d".into()),
    };
    let seconds = n
        .checked_mul(factor)
        .filter(|n| *n > 0)
        .ok_or("invalid backup interval")?;
    Ok(Duration::from_secs(seconds))
}

async fn serve(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut data = "data".to_string();
    let mut addr: SocketAddr = "127.0.0.1:7878".parse()?;
    let mut capacity = 64usize;
    let mut stdio_mode = false;
    let mut student = None;
    let mut no_dashboard = false;
    let mut addr_given = false;
    let mut embedder = None;
    let mut http_mode = false;
    let mut timezone = None;
    let mut max_sessions = None;
    let mut public_host = None;
    let mut auth_store = None;
    let mut secret_file = None;
    let mut cimd_origins = Vec::new();
    let mut allow = Allowlist::default();
    let mut allow_given = false;
    let mut allow_file = None;
    let mut client_ip_header = None;
    let mut limits = Vec::new();
    let mut email_from = None;
    let mut operator = None;
    let mut backup_dir = None;
    let mut backup_every = None;
    let mut backup_keep = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value\n{USAGE}"));
        match flag.as_str() {
            "--data" => data = value()?.clone(),
            "--addr" => {
                addr = value()?.parse()?;
                addr_given = true;
            }
            "--capacity" => capacity = value()?.parse()?,
            "--backup-dir" => backup_dir = Some(value()?.clone()),
            "--backup-every" => backup_every = Some(parse_backup_interval(value()?)?),
            "--backup-keep" => backup_keep = Some(value()?.parse::<usize>()?),
            "--stdio" => stdio_mode = true,
            "--http" => http_mode = true,
            "--student" => student = Some(value()?.clone()),
            "--no-dashboard" => no_dashboard = true,
            "--embedder" => embedder = Some(value()?.parse::<EmbedderChoice>()?),
            "--timezone" => timezone = Some(value()?.clone()),
            "--max-sessions" => max_sessions = Some(value()?.parse::<usize>()?),
            "--public-host" => public_host = Some(value()?.clone()),
            "--auth-store" => auth_store = Some(value()?.clone()),
            "--github-client-secret-file" => secret_file = Some(value()?.clone()),
            "--cimd-origin" => cimd_origins.push(value()?.clone()),
            "--allow-github-id" | "--allow-github-login" => {
                let v = value()?;
                if flag == "--allow-github-id" && v.trim().parse::<u64>().is_err() {
                    return Err(format!("--allow-github-id `{v}` is not a numeric user id").into());
                }
                allow.add(v)?;
                allow_given = true;
            }
            "--allow-github-file" => allow_file = Some(value()?.clone()),
            "--allow-email" => {
                allow.add_email(value()?)?;
                allow_given = true;
            }
            "--email-from" => email_from = Some(value()?.clone()),
            "--operator" => operator = Some(value()?.clone()),
            "--client-ip-header" => client_ip_header = Some(value()?.clone()),
            "--limit" => limits.push(value()?.clone()),
            _ => return Err(USAGE.into()),
        }
    }
    if stdio_mode && http_mode {
        return Err(format!("--stdio and --http conflict: pick one\n{USAGE}").into());
    }
    if !http_mode && (backup_dir.is_some() || backup_every.is_some() || backup_keep.is_some()) {
        return Err("backup options require --http".into());
    }
    if !http_mode && (timezone.is_some() || max_sessions.is_some()) {
        return Err(format!("--timezone and --max-sessions are for --http only\n{USAGE}").into());
    }
    if public_host.is_none()
        && (auth_store.is_some()
            || secret_file.is_some()
            || !cimd_origins.is_empty()
            || allow_given
            || allow_file.is_some()
            || client_ip_header.is_some()
            || email_from.is_some()
            || operator.is_some()
            || !limits.is_empty())
    {
        return Err(format!(
            "--auth-store, --github-client-secret-file, --cimd-origin, --allow-github-*, \
             --allow-email, --email-from, --operator, --client-ip-header and --limit are for \
             --public-host only\n{USAGE}"
        )
        .into());
    }
    if public_host.is_some() && !http_mode {
        return Err(format!("--public-host needs --http\n{USAGE}").into());
    }
    if http_mode {
        if student.is_some() || no_dashboard {
            return Err(format!(
                "--student and --no-dashboard are for --stdio: under --http the student is in \
                 each request's URL\n{USAGE}"
            )
            .into());
        }
        let mut cfg = HttpConfig::new(data);
        cfg.addr = addr;
        cfg.capacity = capacity;
        cfg.backup_dir = backup_dir.map(Into::into);
        if let Some(every) = backup_every {
            cfg.backup_every = every;
        }
        if let Some(keep) = backup_keep {
            cfg.backup_keep = keep;
        }
        cfg.embedder = embedder.unwrap_or(EmbedderChoice::None);
        if let Some(tz) = timezone {
            cfg.timezone = tz;
        }
        if let Some(n) = max_sessions {
            cfg.http.max_sessions = n;
        }
        if let Some(host) = public_host {
            let mut public = PublicConfig::new(host);
            public.github = GithubConfig::from_env(
                |k| std::env::var(k).ok(),
                secret_file.as_deref().map(std::path::Path::new),
            )?;
            public.email = EmailConfig::from_env(|k| std::env::var(k).ok(), email_from.as_deref())?;
            public.auth_store = auth_store.map(Into::into);
            public.cimd_origins = cimd_origins;
            if let Ok(list) = std::env::var("KEYSTONE_ALLOW_GITHUB") {
                allow
                    .add_entries(&list)
                    .map_err(|e| format!("KEYSTONE_ALLOW_GITHUB: {e}"))?;
            }
            if let Ok(list) = std::env::var("KEYSTONE_ALLOW_EMAIL") {
                allow
                    .add_emails(&list)
                    .map_err(|e| format!("KEYSTONE_ALLOW_EMAIL: {e}"))?;
            }
            let allow_file =
                allow_file.or_else(|| std::env::var("KEYSTONE_ALLOW_GITHUB_FILE").ok());
            if let Some(path) = allow_file {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read the allowlist {path}: {e}"))?;
                allow
                    .add_entries(&text)
                    .map_err(|e| format!("the allowlist {path}: {e}"))?;
            }
            public.allow = allow;
            // The flag wins over the environment; an empty (or all-whitespace) value is unset.
            // The shape is validated when public mode starts ([`Settings::new`]).
            public.operator = operator
                .or_else(|| std::env::var(ENV_OPERATOR).ok())
                .map(|o| o.trim().to_string())
                .filter(|o| !o.is_empty());
            public.client_ip_header =
                client_ip_header.or_else(|| std::env::var("KEYSTONE_CLIENT_IP_HEADER").ok());
            if let Ok(specs) = std::env::var("KEYSTONE_LIMITS") {
                public
                    .limits
                    .set_all(&specs)
                    .map_err(|e| format!("KEYSTONE_LIMITS: {e}"))?;
            }
            for spec in &limits {
                public.limits.set(spec)?;
            }
            cfg.public = Some(public);
        }
        return http_serve::run(cfg).await;
    }
    if stdio_mode {
        let student = student.ok_or(format!("--stdio needs --student ID\n{USAGE}"))?;
        if no_dashboard && addr_given {
            return Err(format!(
                "--no-dashboard and --addr conflict: --addr is where the dashboard listens\n{USAGE}"
            )
            .into());
        }
        return stdio::run(StdioConfig {
            data: data.into(),
            student,
            capacity,
            dashboard: (!no_dashboard).then_some(addr),
            embedder: embedder.unwrap_or(EmbedderChoice::None),
        })
        .await;
    }
    if student.is_some() || no_dashboard || embedder.is_some() {
        return Err(format!(
            "--student, --no-dashboard and --embedder need --stdio (or --http, for --embedder)\n{USAGE}"
        )
        .into());
    }
    dashboard::check_listen_addr(addr)?;
    let manager = Arc::new(StoreManager::new(&data, capacity, StoreConfig::default())?);
    let feed = ChangeFeed::new();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(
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
