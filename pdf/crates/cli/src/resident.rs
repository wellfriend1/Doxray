//! Serial, in-process SDK execution for the commands with request-local state.
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{CommandFactory, Parser};
use serde_json::{json, Value};

use crate::{classify_error, open_engine, run_extract_tables, run_extract_text, Cli, Commands};

const MAX_LINE: usize = 1024 * 1024;
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const RECYCLE_REQUESTS: usize = 200;
const CPU_CHECK_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
struct RequestLimits {
    timeout: Duration,
    output_bytes: u64,
    cpu: Option<(Duration, Duration)>,
}

impl RequestLimits {
    fn parse(value: &Value) -> Option<Self> {
        let mut limits = Self {
            timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
            output_bytes: MAX_OUTPUT,
            cpu: None,
        };
        if value.is_null() {
            return Some(limits);
        }
        for (key, setting) in value.as_object()? {
            let amount = setting.as_u64().filter(|amount| *amount > 0)?;
            match key.as_str() {
                "timeoutMs" => limits.timeout = Duration::from_millis(amount.min(3_600_000)),
                "outputBytes" => limits.output_bytes = amount.min(MAX_OUTPUT),
                "cpuSeconds" => {
                    limits.cpu = Some((process_cpu_time()?, Duration::from_secs(amount)));
                }
                _ => return None,
            }
        }
        Some(limits)
    }
}

#[cfg(target_os = "linux")]
fn process_cpu_time() -> Option<Duration> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is writable and CLOCK_PROCESS_CPUTIME_ID is a process clock.
    if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) } != 0 {
        return None;
    }
    Some(Duration::new(
        time.tv_sec.try_into().ok()?,
        time.tv_nsec.try_into().ok()?,
    ))
}

#[cfg(not(target_os = "linux"))]
fn process_cpu_time() -> Option<Duration> {
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WorkerGrant {
    threads: usize,
    niceness: u8,
}

type WorkerPool = Mutex<Option<(WorkerGrant, Arc<rayon::ThreadPool>)>>;

pub(super) fn entry(args: &[std::ffi::OsString]) -> Option<io::Result<()>> {
    match args.get(1).and_then(|arg| arg.to_str()) {
        Some("serve") if args.get(2).is_some_and(|arg| arg == "--stdio") => Some((|| {
            let secret_fd = match &args[3..] {
                [] => None,
                [flag, value] if flag == "--secrets-fd" => Some(secrets_descriptor(value)?),
                _ => return Err(io::Error::other("invalid resident startup arguments")),
            };
            let (tx, rx) = mpsc::sync_channel(1);
            let receiver = std::thread::current();
            std::thread::spawn(move || read_requests(io::stdin().lock(), tx, receiver));
            serve(rx, &mut io::stdout().lock(), true, secret_fd)
        })()),
        Some("batch") if args.get(2).is_some_and(|arg| arg == "--manifest") && args.len() == 4 => {
            Some((|| {
                let manifest = std::fs::File::open(&args[3])?;
                let (tx, rx) = mpsc::sync_channel(1);
                let receiver = std::thread::current();
                std::thread::spawn(move || {
                    read_requests(io::BufReader::new(manifest), tx, receiver)
                });
                serve(rx, &mut io::stdout().lock(), false, None)
            })())
        }
        _ => None,
    }
}

#[cfg(unix)]
fn secrets_descriptor(value: &std::ffi::OsStr) -> io::Result<i32> {
    let fd = value
        .to_str()
        .and_then(|value| value.parse::<i32>().ok())
        .filter(|fd| *fd >= 3)
        .ok_or_else(|| io::Error::other("invalid resident secrets descriptor"))?;
    // SAFETY: fcntl checks descriptor validity without taking ownership.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::other("invalid resident secrets descriptor"));
    }
    Ok(fd)
}

#[cfg(not(unix))]
fn secrets_descriptor(_value: &std::ffi::OsStr) -> io::Result<i32> {
    Err(io::Error::other(
        "resident secrets descriptors require Unix",
    ))
}

fn read_requests(
    mut input: impl BufRead,
    tx: mpsc::SyncSender<io::Result<Value>>,
    receiver: std::thread::Thread,
) {
    loop {
        let mut line = Vec::new();
        let result = input
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line);
        let message = match result {
            Ok(0) => break,
            Ok(size) if size <= MAX_LINE => serde_json::from_slice(&line).map_err(io::Error::other),
            Ok(_) => {
                let _ = tx.send(Err(io::Error::other("resident request is too large")));
                break;
            }
            Err(error) => {
                let _ = tx.send(Err(error));
                break;
            }
        };
        if tx.send(message).is_err() {
            break;
        }
        receiver.unpark();
    }
    drop(tx);
    receiver.unpark();
}

fn send(output: &mut impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn serve(
    requests: mpsc::Receiver<io::Result<Value>>,
    output: &mut impl Write,
    interactive: bool,
    secret_fd: Option<i32>,
) -> io::Result<()> {
    if interactive {
        let mut limits = vec!["timeoutMs", "outputBytes"];
        if process_cpu_time().is_some() {
            limits.push("cpuSeconds");
        }
        send(
            output,
            &json!({
                "op":"hello","protocol":1,"engine":"wellfriendpdf","version":env!("CARGO_PKG_VERSION"),
                "pid":std::process::id(),"serial":true,
                "capabilities":{"run":true,"cancel":true,"ping":true,"shutdown":true,"cwd":true,
                    "threads":true,"env":false,"niceness":cfg!(target_os = "linux"),"secretsFd":secret_fd.is_some()},
                "limits":limits,"recycle":{"afterRequests":RECYCLE_REQUESTS}
            }),
        )?;
    }

    let pool = Arc::new(WorkerPool::new(None));
    let mut completed = 0;
    let mut shutdown = false;
    let mut pending = None;
    while !shutdown {
        let request = match pending.take().or_else(|| requests.recv().ok()) {
            Some(request) => request?,
            None => return Ok(()),
        };
        let id = request["id"].as_str().unwrap_or("");
        match request["op"].as_str() {
            Some("shutdown") if interactive => return Ok(()),
            // A result can cross a cancellation in flight. Ignore the stale
            // control message without affecting the next request.
            Some("cancel") if interactive => continue,
            Some("ping") if interactive => {
                send(
                    output,
                    &json!({"op":"pong","id":id,"busy":false,"requests":completed}),
                )?;
                continue;
            }
            Some("run") => {}
            _ => return Err(io::Error::other("invalid resident operation")),
        }
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        {
            return Err(io::Error::other("invalid resident request id"));
        }
        let uses_secrets = request["secretsFd"].as_bool() == Some(true);
        let Some(limits) = RequestLimits::parse(&request["limits"]) else {
            send(
                output,
                &json!({"op":"result","id":id,"exitCode":1,"refused":"limits","requests":completed,"recycle":false}),
            )?;
            continue;
        };
        let deadline = Instant::now() + limits.timeout;
        let (tx, rx) = mpsc::sync_channel(1);
        let job_id = id.to_owned();
        let pool = Arc::clone(&pool);
        let cancel = wellfriendpdf_engine::CancelToken::new();
        let render_cancel = cancel.clone();
        let receiver = std::thread::current();
        std::thread::Builder::new()
            .stack_size(crate::WORKER_STACK_BYTES)
            .spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    execute(
                        &request,
                        &pool,
                        &render_cancel,
                        secret_fd,
                        limits.output_bytes,
                    )
                });
                drop(pool);
                let _ = tx.send(result);
                receiver.unpark();
            })?;

        let (mut result, recycle) = loop {
            if let Some((start, budget)) = limits.cpu {
                match process_cpu_time() {
                    Some(now) if now.saturating_sub(start) < budget => {}
                    Some(_) => break (json!({"exitCode":1,"killed":"cpu"}), true),
                    None => {
                        break (
                            json!({"exitCode":1,"stderr":"SDK CPU clock unavailable"}),
                            true,
                        )
                    }
                }
            }
            if let Ok(result) = rx.try_recv() {
                break match result {
                    Ok(result) => (result, false),
                    Err(_) => (
                        json!({"exitCode":1,"stderr":"SDK request panicked","panic":true}),
                        true,
                    ),
                };
            }
            let now = Instant::now();
            if now >= deadline {
                break (json!({"exitCode":1,"killed":"timeout"}), true);
            }
            let mut wait = deadline - now;
            if limits.cpu.is_some() {
                wait = wait.min(CPU_CHECK_INTERVAL);
            }
            if !interactive || pending.is_some() || shutdown {
                std::thread::park_timeout(wait);
                continue;
            }
            match requests.try_recv() {
                Ok(Ok(message)) if message["op"] == "cancel" && message["id"] == job_id => {
                    break (json!({"exitCode":1,"killed":"cancelled"}), true);
                }
                Ok(Ok(message)) if message["op"] == "cancel" => {}
                Ok(Ok(message)) if message["op"] == "ping" => {
                    send(
                        output,
                        &json!({"op":"pong","id":message["id"],"busy":true,"requests":completed}),
                    )?;
                }
                Ok(Ok(message)) if message["op"] == "shutdown" => shutdown = true,
                Ok(message) => pending = Some(message),
                Err(mpsc::TryRecvError::Empty) => std::thread::park_timeout(wait),
                Err(mpsc::TryRecvError::Disconnected) => {
                    break (json!({"exitCode":1,"killed":"cancelled"}), true);
                }
            }
        };
        if recycle {
            cancel.cancel();
        }
        completed += 1;
        // Keep a process that handled a secret from serving another job.
        let recycle = recycle
            || (interactive
                && (completed >= RECYCLE_REQUESTS || (uses_secrets && secret_fd.is_some())));
        result["id"] = json!(job_id);
        result["op"] = json!("result");
        result["requests"] = json!(completed);
        result["recycle"] = json!(recycle);
        if let Some(bytes) = peak_rss_bytes() {
            result["rssBytes"] = json!(bytes);
        }
        send(output, &result)?;
        if recycle {
            // There is no safe way to abandon a running renderer thread and
            // reuse this address space. Exiting the CLI stops the whole job.
            if !interactive {
                return Err(io::Error::other(
                    "batch stopped because its worker could not be reused",
                ));
            }
            return Ok(());
        }
    }
    Ok(())
}

fn peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let high_water_mark = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?;
    high_water_mark
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

fn execute(
    request: &Value,
    pools: &WorkerPool,
    cancel: &wellfriendpdf_engine::CancelToken,
    secret_fd: Option<i32>,
    output_limit: u64,
) -> Value {
    let niceness = match request.get("niceness") {
        None => 0,
        Some(value) => match value.as_u64() {
            Some(0) => 0,
            Some(n @ 1..=19) if cfg!(target_os = "linux") => n as u8,
            _ => return refusal("niceness"),
        },
    };
    let threads = match request.get("threads") {
        None => 1,
        Some(value) => match value.as_u64() {
            Some(n @ 1..=64) => n as usize,
            _ => return refusal("thread-budget"),
        },
    };
    let Some(args) = request["args"].as_array() else {
        return refusal("args");
    };
    let Some(args) = args.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
        return refusal("args");
    };
    if !matches!(
        args.first(),
        Some(
            &("info"
                | "extract-text"
                | "extract-tables"
                | "pdf-to-jpg"
                | "merge"
                | "extract-pages"
                | "repair"
                | "decrypt"
                | "docx-to-pdf"
                | "xlsx-to-pdf"
                | "pptx-to-pdf")
        )
    ) {
        return refusal("unsupported-command");
    }
    if args.iter().any(|arg| {
        let flag = arg.split('=').next().unwrap_or_default();
        matches!(flag, "--secrets-fd" | "--secrets-file")
            || crate::secret_args::SECRET_FLAGS
                .iter()
                .any(|secret| flag.strip_prefix("--") == Some(secret))
    }) {
        return refusal("secrets");
    }
    let mut argv: Vec<std::ffi::OsString> = std::iter::once("wellfriendpdf")
        .chain(args)
        .map(Into::into)
        .collect();
    match request.get("secretsFd") {
        None | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => {
            let Some(fd) = secret_fd else {
                return refusal("secrets");
            };
            argv.insert(1, format!("--secrets-fd={fd}").into());
            let Ok(expanded) = crate::secret_args::expand(&Cli::command(), argv) else {
                return refusal("secrets");
            };
            argv = expanded;
        }
        _ => return refusal("secrets"),
    }
    let Ok(cli) = Cli::try_parse_from(argv) else {
        return refusal("args");
    };
    let cwd = request["cwd"].as_str().map(Path::new);
    if cwd.is_some_and(|path| !path.is_absolute()) || cli.threads.is_some() {
        return refusal("args");
    }
    let threads = threads.min(crate::workers_for_address_space(
        crate::address_space_limit(),
    ));
    let Some(pool) = pool_for(pools, WorkerGrant { threads, niceness }) else {
        return refusal("thread-budget");
    };
    let outcome = pool.install(|| match cli.command {
        Commands::Info(mut args) if args.json => {
            if !resolve(cwd, &mut args.pdf) {
                return refusal("paths");
            }
            serializable_info(&args.pdf, &args.password)
        }
        Commands::ExtractText(mut args) if args.ocr.is_none() => {
            if !resolve(cwd, &mut args.pdf)
                || !args
                    .output
                    .as_mut()
                    .is_some_and(|output| resolve(cwd, output))
            {
                return refusal("paths");
            }
            native(|| run_extract_text(args))
        }
        Commands::ExtractTables(mut args) if args.ocr.is_none() => {
            if !resolve(cwd, &mut args.pdf)
                || !args
                    .output
                    .as_mut()
                    .is_some_and(|output| resolve(cwd, output))
            {
                return refusal("paths");
            }
            native(|| run_extract_tables(args))
        }
        Commands::PdfToJpg(mut args) => {
            if !resolve(cwd, &mut args.pdf) || !resolve(cwd, &mut args.out_dir) {
                return refusal("paths");
            }
            command_result(|| crate::pdf_to_jpg_output(args, cancel))
        }
        Commands::Merge(mut args) => {
            let output_label = args.output.clone();
            if !resolve(cwd, &mut args.output)
                || !args.inputs.iter_mut().all(|path| resolve(cwd, path))
            {
                return refusal("paths");
            }
            command_result(|| crate::merge_output(args, &output_label))
        }
        Commands::ExtractPages(mut args) => {
            let output_label = args.output.clone();
            if !resolve(cwd, &mut args.pdf) || !resolve(cwd, &mut args.output) {
                return refusal("paths");
            }
            command_result(|| crate::extract_pages_output(args, &output_label))
        }
        Commands::Repair(mut args) => {
            let output_label = args.output.clone();
            if !resolve(cwd, &mut args.pdf) || !resolve(cwd, &mut args.output) {
                return refusal("paths");
            }
            command_result(|| crate::repair_output(args, &output_label))
        }
        Commands::Decrypt(mut args) => {
            let output_label = args.output.clone();
            if !resolve(cwd, &mut args.pdf) || !resolve(cwd, &mut args.output) {
                return refusal("paths");
            }
            command_result(|| crate::decrypt_output(args, &output_label))
        }
        Commands::DocxToPdf(args) => office(args, cwd, crate::OfficeToPdfFormat::Docx),
        Commands::XlsxToPdf(args) => office(args, cwd, crate::OfficeToPdfFormat::Xlsx),
        Commands::PptxToPdf(args) => office(args, cwd, crate::OfficeToPdfFormat::Pptx),
        _ => refusal("unsupported-arguments"),
    });
    let bytes = outcome["stdout"].as_str().unwrap_or("").len()
        + outcome["stderr"].as_str().unwrap_or("").len();
    if bytes as u64 > output_limit {
        json!({"exitCode":1,"killed":"output","outputExceeded":true})
    } else {
        outcome
    }
}

fn office(
    mut args: crate::OfficeToPdfArgs,
    cwd: Option<&Path>,
    format: crate::OfficeToPdfFormat,
) -> Value {
    let input_label = args.input.clone();
    let output_label = args.output.clone();
    if !resolve(cwd, &mut args.input) || !resolve(cwd, &mut args.output) {
        return refusal("paths");
    }
    command_result(|| crate::office_to_pdf_output(args, format, &input_label, &output_label))
}

fn pool_for(pools: &WorkerPool, grant: WorkerGrant) -> Option<Arc<rayon::ThreadPool>> {
    let mut cached = pools.lock().ok()?;
    if let Some((previous, pool)) = &*cached {
        if *previous == grant {
            return Some(Arc::clone(pool));
        }
    }
    // Release the old pool before changing its size or scheduling priority.
    *cached = None;
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(grant.threads)
            .stack_size(crate::WORKER_STACK_BYTES)
            .build()
            .ok()?,
    );
    #[cfg(target_os = "linux")]
    if grant.niceness != 0
        && !pool
            .broadcast(|_| lower_thread_priority(grant.niceness))
            .into_iter()
            .all(|ok| ok)
    {
        return None;
    }
    *cached = Some((grant, Arc::clone(&pool)));
    Some(pool)
}

#[cfg(target_os = "linux")]
fn lower_thread_priority(niceness: u8) -> bool {
    let desired = i32::from(niceness);
    // Linux treats who=0 as the calling thread. Apply only lower priorities
    // so the process may run without elevated permissions.
    unsafe {
        libc::getpriority(libc::PRIO_PROCESS, 0) >= desired
            || libc::setpriority(libc::PRIO_PROCESS, 0, desired) == 0
    }
}

fn resolve(cwd: Option<&Path>, path: &mut PathBuf) -> bool {
    if path.is_absolute() {
        return true;
    }
    if let Some(cwd) = cwd {
        *path = cwd.join(&*path);
        return true;
    }
    false
}

type CommandError = Box<dyn std::error::Error>;

fn serializable_info(path: &Path, password: &Option<String>) -> Value {
    command_result(|| {
        let info = open_engine(path, password)?.document_info()?;
        Ok((
            format!("{}\n", serde_json::to_string_pretty(&info)?),
            String::new(),
        ))
    })
}

fn native(command: impl FnOnce() -> Result<(), CommandError>) -> Value {
    command_result(|| command().map(|()| (String::new(), String::new())))
}

fn command_result(command: impl FnOnce() -> Result<(String, String), CommandError>) -> Value {
    match command() {
        Ok((stdout, stderr)) => json!({"exitCode":0,"stdout":stdout,"stderr":stderr}),
        Err(error) => {
            let code = classify_error(error.as_ref());
            json!({"exitCode":code.code(),"stderr":format!("wellfriendpdf: {}: {}\n", code.label(), error)})
        }
    }
}

fn refusal(reason: &str) -> Value {
    json!({"exitCode":2,"refused":reason})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_only_the_pool_with_the_granted_thread_count() {
        let cache = WorkerPool::new(None);
        let grant = WorkerGrant {
            threads: 2,
            niceness: 0,
        };
        let pool = pool_for(&cache, grant).unwrap();
        assert_eq!(pool.install(rayon::current_num_threads), 2);
        assert!(Arc::ptr_eq(&pool, &pool_for(&cache, grant).unwrap()));
        drop(pool);
        let smaller = pool_for(
            &cache,
            WorkerGrant {
                threads: 1,
                ..grant
            },
        )
        .unwrap();
        assert_eq!(smaller.install(rayon::current_num_threads), 1);
    }

    #[test]
    fn refuses_secret_arguments_and_unsupported_limits_before_execution() {
        let cache = WorkerPool::new(None);
        assert_eq!(
            execute(
                &json!({"args":["info","/unused.pdf","--json","--secrets-fd=3"]}),
                &cache,
                &wellfriendpdf_engine::CancelToken::none(),
                None,
                MAX_OUTPUT,
            )["refused"],
            "secrets"
        );
        assert!(RequestLimits::parse(&json!({"memoryMb":32})).is_none());
        assert!(RequestLimits::parse(&json!({"cpuSeconds":0})).is_none());
        assert!(cache.lock().unwrap().is_none());
    }
}
