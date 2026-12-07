use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{json, Value};

#[test]
fn batch_converts_native_office_documents_with_one_shot_output_parity() {
    let sdk = env!("CARGO_BIN_EXE_wellfriendpdf");
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/minimal.pdf");
    let root = std::env::temp_dir().join(format!("wf-office-batch-{}", std::process::id()));
    let cold = root.join("cold");
    let batch = root.join("batch");
    fs::create_dir_all(&cold).unwrap();
    fs::create_dir(&batch).unwrap();

    let mut manifest = String::new();
    let formats = ["docx", "xlsx", "pptx"];
    for format in formats {
        let input = format!("input.{format}");
        let export = Command::new(sdk)
            .current_dir(&cold)
            .args([format!("pdf-to-{format}").as_str()])
            .arg(&fixture)
            .args(["-o", &input])
            .output()
            .unwrap();
        assert!(export.status.success(), "{:?}", export.stderr);
        fs::copy(cold.join(&input), batch.join(&input)).unwrap();
        let line = json!({
            "op":"run","id":format,"cwd":batch,
            "args":[format!("{format}-to-pdf"),input,"-o",format!("{format}.pdf"),"--json"]
        });
        manifest.push_str(&format!("{line}\n"));
    }
    let manifest_path = root.join("documents.jsonl");
    fs::write(&manifest_path, manifest).unwrap();
    let result = Command::new(sdk)
        .args(["batch", "--manifest"])
        .arg(manifest_path)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    let output = std::str::from_utf8(&result.stdout).unwrap();
    let mut rows = output
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    for format in formats {
        let name = format!("{format}.pdf");
        let comparison = Command::new(sdk)
            .current_dir(&cold)
            .args([
                &format!("{format}-to-pdf"),
                &format!("input.{format}"),
                "-o",
                &name,
                "--json",
            ])
            .output()
            .unwrap();
        assert!(comparison.status.success(), "{:?}", comparison.stderr);
        let row = rows.next().unwrap();
        assert_eq!(row["id"], format);
        assert_eq!(row["exitCode"], 0, "{row}");
        assert_eq!(
            row["stdout"],
            std::str::from_utf8(&comparison.stdout).unwrap()
        );
        let pdf = fs::read(batch.join(&name)).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert_eq!(pdf, fs::read(cold.join(&name)).unwrap());
    }
    assert!(rows.next().is_none(), "unexpected batch results");
    fs::remove_dir_all(root).unwrap();
}
