use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

#[test]
fn stdio_reuses_one_process_and_matches_cold_info() {
    let pdf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let exe = env!("CARGO_BIN_EXE_wellfriendpdf");
    let cold = Command::new(exe)
        .arg("info")
        .arg(&pdf)
        .arg("--json")
        .output()
        .unwrap();
    assert!(cold.status.success(), "{:?}", cold.stderr);

    let mut child = Command::new(exe)
        .args(["serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut read = || {
        let mut line = String::new();
        assert!(
            reader.read_line(&mut line).unwrap() > 0,
            "resident process exited"
        );
        serde_json::from_str::<Value>(&line).unwrap()
    };
    let hello = read();
    assert_eq!(hello["op"], "hello");
    for id in 1..=2 {
        let request = json!({
            "op":"run","id":id.to_string(),"args":["info",pdf,"--json"],"threads":2
        });
        #[cfg(target_os = "linux")]
        let request = {
            assert_eq!(hello["capabilities"]["niceness"], true);
            let mut request = request;
            request["niceness"] = json!(if id == 1 { 10 } else { 16 });
            request
        };
        let id = id.to_string();
        writeln!(input, "{request}").unwrap();
        let response = read();
        assert_eq!(response["id"], id);
        assert_eq!(response["exitCode"], 0);
        assert_eq!(
            response["stdout"],
            std::str::from_utf8(&cold.stdout).unwrap()
        );
        writeln!(input, "{}", json!({"op":"cancel","id":id})).unwrap();
        #[cfg(target_os = "linux")]
        {
            let nice = request["niceness"].as_u64().unwrap();
            let task_dir = format!("/proc/{}/task", child.id());
            let workers_at_grant = std::fs::read_dir(task_dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
                .filter_map(|stat| {
                    stat.rsplit_once(')')?
                        .1
                        .split_ascii_whitespace()
                        .nth(16)?
                        .parse::<u64>()
                        .ok()
                })
                .filter(|priority| *priority >= nice)
                .count();
            assert!(workers_at_grant >= 1, "no SDK workers at nice {nice}");
        }
    }
    writeln!(input, "{}", json!({"op":"shutdown"})).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[cfg(target_os = "linux")]
#[test]
fn cpu_limited_render_retires_the_resident_process() {
    let pdf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let dir = std::env::temp_dir().join(format!("wf-resident-cpu-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wellfriendpdf"))
        .args(["serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let hello: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert!(hello["limits"]
        .as_array()
        .unwrap()
        .contains(&json!("cpuSeconds")));
    let request = json!({
        "op":"run","id":"cpu-limited","threads":1,
        "args":["pdf-to-jpg",pdf,"--out-dir",dir,"--dpi","500","-p","1-14"],
        "limits":{"cpuSeconds":1,"timeoutMs":30000}
    });
    writeln!(input, "{request}").unwrap();
    let result: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    drop(input);
    let status = child.wait().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(status.success());
    assert_eq!(result["id"], "cpu-limited");
    assert_eq!(result["killed"], "cpu", "{result}");
    assert_eq!(result["recycle"], true);
}

#[test]
fn greyscale_png_export_produces_single_channel_png() {
    let pdf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let directory = std::env::temp_dir().join(format!("wf-gray-export-{}", std::process::id()));
    let result = Command::new(env!("CARGO_BIN_EXE_wellfriendpdf"))
        .arg("pdf-to-jpg")
        .arg(pdf)
        .args([
            "--out-dir",
            directory.to_str().unwrap(),
            "-p",
            "1",
            "-f",
            "png",
            "--gray",
            "--png-compact",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    let png = std::fs::read(directory.join("page-001.png")).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(png[25], 0, "expected grayscale PNG color type");
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn batch_keeps_manifest_order_and_bounds_command_output() {
    let pdf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let directory = std::env::temp_dir().join(format!("wf-batch-test-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let manifest = directory.join("operations.jsonl");
    let first =
        json!({"op":"run","id":"bounded","args":["info",pdf,"--json"],"limits":{"outputBytes":8}});
    let second = json!({"op":"run","id":"unbounded","args":["info",pdf,"--json"],"threads":1});
    std::fs::write(&manifest, format!("{first}\n{second}\n")).unwrap();
    let outcome = Command::new(env!("CARGO_BIN_EXE_wellfriendpdf"))
        .args(["batch", "--manifest"])
        .arg(manifest)
        .output()
        .unwrap();
    assert!(outcome.status.success(), "{:?}", outcome.stderr);
    let lines: Vec<Value> = std::str::from_utf8(&outcome.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["id"], "bounded");
    assert_eq!(lines[0]["killed"], "output");
    assert_eq!(lines[1]["id"], "unbounded");
    assert_eq!(lines[1]["exitCode"], 0);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn batch_hard_timeout_preserves_the_completed_prefix() {
    let pdf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let directory = std::env::temp_dir().join(format!("wf-batch-timeout-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let manifest = directory.join("operations.jsonl");
    let completed = directory.join("completed");
    let stalled = directory.join("stalled");
    let skipped = directory.join("skipped");
    let first = json!({
        "op": "run", "id": "completed",
        "args": ["pdf-to-jpg", pdf, "--out-dir", completed, "--dpi", "30", "-p", "1", "-f", "png"]
    });
    let second = json!({
        "op": "run", "id": "timed-out",
        "args": ["pdf-to-jpg", pdf, "--out-dir", stalled, "--dpi", "170", "-p", "all"],
        "limits": {"timeoutMs": 1}, "threads": 1
    });
    let third = json!({
        "op": "run", "id": "unstarted",
        "args": ["pdf-to-jpg", pdf, "--out-dir", skipped, "--dpi", "30", "-p", "1", "-f", "png"]
    });
    std::fs::write(&manifest, format!("{first}\n{second}\n{third}\n")).unwrap();
    let outcome = Command::new(env!("CARGO_BIN_EXE_wellfriendpdf"))
        .args(["batch", "--manifest"])
        .arg(manifest)
        .output()
        .unwrap();
    assert!(!outcome.status.success());
    let rows: Vec<Value> = std::str::from_utf8(&outcome.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "completed");
    assert_eq!(rows[0]["exitCode"], 0);
    assert_eq!(rows[1]["id"], "timed-out");
    assert_eq!(rows[1]["killed"], "timeout");
    assert_eq!(rows[1]["recycle"], true);
    assert!(std::fs::read(completed.join("page-001.png"))
        .unwrap()
        .starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(!skipped.exists());
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn one_shot_accepts_password_from_an_inherited_descriptor() {
    let pdf =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let directory = std::env::temp_dir().join(format!("wf-secrets-fd-test-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let secret = directory.join("secret.json");
    std::fs::write(&secret, br#"{"password":""}"#).unwrap();
    let outcome = Command::new("sh")
        .args([
            "-c",
            r#"exec 3<"$2"; exec "$1" info "$3" --json --secrets-fd 3"#,
            "sdk-fd-test",
        ])
        .arg(env!("CARGO_BIN_EXE_wellfriendpdf"))
        .arg(secret)
        .arg(pdf)
        .output()
        .unwrap();
    assert!(outcome.status.success(), "{:?}", outcome.stderr);
    assert_eq!(
        serde_json::from_slice::<Value>(&outcome.stdout).unwrap()["page_count"],
        14
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn batch_document_writes_match_one_shot_with_request_local_paths() {
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let root =
        std::env::temp_dir().join(format!("wf-batch-document-writes-{}", std::process::id()));
    let cold_dir = root.join("cold");
    let batch_dir = root.join("batch");
    for directory in [&cold_dir, &batch_dir] {
        std::fs::create_dir_all(directory).unwrap();
        std::fs::copy(&fixture, directory.join("input.pdf")).unwrap();
    }

    let exe = env!("CARGO_BIN_EXE_wellfriendpdf");
    let cases: [(&[&str], &str); 3] = [
        (&["merge", "input.pdf", "input.pdf", "--json"], "merged.pdf"),
        (
            &["extract-pages", "input.pdf", "2,1,2", "--json"],
            "extracted.pdf",
        ),
        (&["repair", "input.pdf"], "repaired.pdf"),
    ];
    let manifest = root.join("write.jsonl");
    let mut requests = std::fs::File::create(&manifest).unwrap();
    writeln!(
        requests,
        "{}",
        json!({"op":"run","id":"forbidden","cwd":batch_dir,"args":["merge","input.pdf","--passwords=secret"]})
    )
    .unwrap();
    for (index, (args, _)) in cases.iter().enumerate() {
        writeln!(
            requests,
            "{}",
            json!({"op":"run","id":index.to_string(),"cwd":batch_dir,"args":args})
        )
        .unwrap();
    }
    drop(requests);

    let batch = Command::new(exe)
        .args(["batch", "--manifest"])
        .arg(manifest)
        .output()
        .unwrap();
    assert!(batch.status.success(), "{:?}", batch.stderr);
    let batch_output = std::str::from_utf8(&batch.stdout).unwrap();
    let mut results = batch_output.lines().map(|line| {
        serde_json::from_str::<Value>(line).unwrap_or_else(|err| panic!("{err}: {line}"))
    });
    assert_eq!(results.next().unwrap()["refused"], "secrets");

    for (index, (args, output)) in cases.into_iter().enumerate() {
        let cold = Command::new(exe)
            .current_dir(&cold_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(cold.status.success(), "{:?}", cold.stderr);
        let result = results.next().unwrap();
        assert_eq!(result["id"], index.to_string());
        assert_eq!(result["exitCode"], 0, "{result}");
        assert_eq!(result["stdout"], std::str::from_utf8(&cold.stdout).unwrap());
        assert_eq!(result["stderr"], std::str::from_utf8(&cold.stderr).unwrap());
        assert_eq!(
            std::fs::read(cold_dir.join(output)).unwrap(),
            std::fs::read(batch_dir.join(output)).unwrap(),
            "{output}"
        );
    }
    assert!(results.next().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn stdio_reads_secret_from_inherited_fd_and_retires_after_the_request() {
    use std::os::unix::fs::OpenOptionsExt;

    let root = std::env::temp_dir().join(format!("wf-resident-secrets-fd-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let input =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/tracemonkey.pdf");
    let exe = env!("CARGO_BIN_EXE_wellfriendpdf");
    let encrypted = root.join("encrypted.pdf");
    let decrypted = root.join("decrypted.pdf");
    let mut encrypt_secrets = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join("encrypt.json"))
        .unwrap();
    encrypt_secrets
        .write_all(br#"{"user-pw":"resident-test-password","owner-pw":"test-owner"}"#)
        .unwrap();
    drop(encrypt_secrets);
    let encryption = Command::new(exe)
        .arg("encrypt")
        .arg(&input)
        .arg("-o")
        .arg(&encrypted)
        .arg("--secrets-file")
        .arg(root.join("encrypt.json"))
        .output()
        .unwrap();
    assert!(encryption.status.success(), "{:?}", encryption.stderr);

    let secret = root.join("decrypt.json");
    let mut decrypt_secrets = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&secret)
        .unwrap();
    decrypt_secrets
        .write_all(br#"{"password":"resident-test-password"}"#)
        .unwrap();
    drop(decrypt_secrets);

    let mut child = Command::new("sh")
        .args([
            "-c",
            r#"exec 3<"$2"; exec "$1" serve --stdio --secrets-fd 3"#,
            "sdk-resident-fd-test",
        ])
        .arg(exe)
        .arg(secret)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut requests = child.stdin.take().unwrap();
    let mut responses = BufReader::new(child.stdout.take().unwrap());
    let mut read = || {
        let mut line = String::new();
        assert!(responses.read_line(&mut line).unwrap() > 0);
        assert!(!line.contains("resident-test-password"));
        serde_json::from_str::<Value>(&line).unwrap()
    };

    assert_eq!(read()["capabilities"]["secretsFd"], true);
    writeln!(
        requests,
        "{}",
        json!({"op":"run","id":"first","args":["info",input,"--json"]})
    )
    .unwrap();
    assert_eq!(read()["exitCode"], 0);
    writeln!(
        requests,
        "{}",
        json!({"op":"run","id":"secret","args":["decrypt",encrypted,"-o",decrypted,"--json"],"secretsFd":true})
    )
    .unwrap();
    let response = read();
    assert_eq!(response["id"], "secret");
    assert_eq!(response["exitCode"], 0, "{response}");
    assert_eq!(response["recycle"], true);
    assert_eq!(responses.read_line(&mut String::new()).unwrap(), 0);
    drop(requests);
    let outcome = child.wait_with_output().unwrap();
    assert!(outcome.status.success(), "{:?}", outcome.stderr);
    assert!(outcome.stderr.is_empty(), "{:?}", outcome.stderr);

    let info = Command::new(exe)
        .arg("info")
        .arg(decrypted)
        .arg("--json")
        .output()
        .unwrap();
    assert!(info.status.success(), "{:?}", info.stderr);
    assert_eq!(
        serde_json::from_slice::<Value>(&info.stdout).unwrap()["page_count"],
        14
    );
    std::fs::remove_dir_all(root).unwrap();
}
