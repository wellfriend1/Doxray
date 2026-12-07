//! `ocr-eval`: evaluation tools for the OCR engine (docs/ocr/quality.md).
//! Run `ocr-eval help` for the subcommands.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ocr_eval::compare::{EngineSource, SourceKind};
use ocr_eval::gate::{self, Tolerances};
use ocr_eval::golden::{GoldenSet, SynthDocOptions, write_synth_doc};
use ocr_eval::run::{self, PredictionSource};
use ocr_eval::score::report::format_table;
use ocr_eval::score::{Report, ScoreOptions};
use ocr_eval::synth::{
    FontLibrary, Layout, SynthScript, generate, script_set, standard_set, write_page,
};
use rayon::prelude::*;

const HELP: &str = "\
ocr-eval: evaluation tools for the Wellfriend OCR engine (docs/ocr/quality.md)

USAGE
  ocr-eval <command> [options]

COMMANDS
  synth      Render the synthetic test set
  validate   Check a golden set's layout and files
  score      Score predictions against a golden set
  compare    Score the engine and Textract/Vision exports side by side
  gate       Fail when a candidate report regresses against a baseline
  calibrate  Fit the word-confidence calibration table
  run        Run an engine command per golden document, then score
  help       Show this text, or `ocr-eval help <command>`

Exit codes: 0 success, 1 gate or engine failure, 2 bad usage or invalid input.
";

const HELP_SYNTH: &str = "\
ocr-eval synth --out DIR [--count N] [--seed S] [--dpi D] [--scripts LIST] [--layouts LIST] [--golden [--select I,J,..] [--round D] [--no-symbols] [--compact]]

  Renders N pages of the standard synthetic set (layouts x degradations).
  --scripts  a set of these scripts instead, cycling scripts, then layouts,
             then degradations: latin, ru, uk, sr (Cyrillic), hi, ar
  --layouts  with --scripts (default: all but short): single, two, ruled,
             borderless, form, short (a title and a short note), and
             with no punctuation at all: list, wordtable, labelform
  Default: <stem>.png, <stem>.truth.json and <stem>.meta.json per page.
  --golden   write golden-set folders instead (<DIR>/synth-NNNN/{source.png,
             expected.json, meta.json}); difficulty follows the degradations
  --select   only these 1-based pages of the standard set
  --round    round truth coordinates to D decimals (keeps fixtures small)
  --no-symbols  leave out per-symbol truth; --compact  unindented expected.json
  Defaults: --count 20 --seed 1 --dpi 200.
";

const HELP_VALIDATE: &str = "\
ocr-eval validate --truth DIR

  Loads the golden set and lists every problem (missing files, bad JSON,
  unknown meta fields, bad language tags, injection documents without
  canaries, tables or word references that do not fit). Exit 2 on problems.
";

const HELP_SCORE: &str = "\
ocr-eval score --truth DIR (--pred DIR | --mock) [options]

  Scores canonical predictions <pred>/<doc-id>.json (with optional
  <doc-id>.metrics.json usage sidecars) against the golden set and prints a
  table of the chosen buckets.
  --pred DIR        canonical predictions
  --mock            replay the truth as the prediction (the mock engine)
  --label NAME      engine name in the report (default: pred dir name or mock)
  --out FILE        write the JSON report (the input to `gate`)
  --bucket NAME     bucket to print; repeatable (default: all and each difficulty)
  --case-fold       compare text case-insensitively
  --iou T           IoU threshold for word, symbol and checkbox hits (0.5)
  --key-fields A,B  field-name substrings for key fields
                    (default: number,date,total,tax_id,vat_id)
";

const HELP_COMPARE: &str = "\
ocr-eval compare --truth DIR [--pred DIR | --mock] --baseline KIND:DIR ... [options]

  Scores several engines over the same golden set with the same metrics and
  prints them side by side. KIND is textract, vision or canonical; a label
  can be given as LABEL=KIND:DIR. A baseline directory holds <doc-id>.json
  (or <doc-id>/*.json for multi-file results) exported from that service
  for the golden source file.
  --out DIR     write <label>.report.json per engine and comparison.json
  --bucket NAME bucket to print (default: all); repeatable
  --case-fold, --iou T, --key-fields A,B, --label NAME   as for score
";

const HELP_GATE: &str = "\
ocr-eval gate --baseline REPORT --candidate REPORT [--tolerances FILE] [--no-floors] [--verbose] [--json FILE]

  Compares two `score` reports bucket by bucket (all, difficulty, language,
  language x difficulty, doc type). Fails (exit 1) when any metric worsens by
  more than its tolerance, a bucket or metric disappears, or (unless
  --no-floors) a ship-target floor is missed. Default tolerances: the
  tolerances.json committed with ocr-eval.
  --verbose  print passing checks too
  --json     write every check as JSON
";

const HELP_CALIBRATE: &str = "\
ocr-eval calibrate --truth DIR (--pred DIR | --mock) --out FILE [--bins N] [--iou T] [--case-fold]

  Fits an isotonic (pool-adjacent-violators) map from raw word confidence to
  the probability the word is correct (box hit at the IoU threshold and equal
  text), writes it as an ocr_core::ConfidenceCalibration JSON table and
  reports the expected calibration error before and after (in-sample and on
  a held-out fifth). Default --bins 10.
";

const HELP_RUN: &str = "\
ocr-eval run --truth DIR --out DIR [--engine-cmd \"CMD ARGS\"] [--report FILE] [score options]

  With --engine-cmd, runs the command once per golden document (no shell;
  placeholders {source} {out} {metrics} {id} {doc_dir}); the command writes
  the canonical prediction to {out}. Wall time is recorded when it writes no
  metrics sidecar. Without --engine-cmd, the predictions already in --out are
  scored. Then scores like `score`. The pipeline's command is
  \"wellfriend-ocr run {source} --out {out}\" (add --mock-truth {doc_dir} to
  replay each document's truth through the pipeline without a provider).
";

/// Parsed flags: values by name (repeatable) and switches.
struct Args {
    values: BTreeMap<String, Vec<String>>,
    switches: Vec<String>,
}

impl Args {
    fn parse(args: &[String], switches: &[&str], values: &[&str]) -> Result<Args, String> {
        let mut out = Args {
            values: BTreeMap::new(),
            switches: Vec::new(),
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if switches.contains(&a.as_str()) {
                out.switches.push(a.clone());
            } else if values.contains(&a.as_str()) {
                let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                out.values.entry(a.clone()).or_default().push(v.clone());
            } else {
                return Err(format!("unknown argument {a:?}"));
            }
        }
        Ok(out)
    }

    fn get(&self, k: &str) -> Option<&str> {
        self.values
            .get(k)
            .and_then(|v| v.last())
            .map(String::as_str)
    }

    fn all(&self, k: &str) -> Vec<String> {
        self.values.get(k).cloned().unwrap_or_default()
    }

    fn has(&self, k: &str) -> bool {
        self.switches.iter().any(|s| s == k)
    }

    fn need(&self, k: &str) -> Result<&str, String> {
        self.get(k).ok_or_else(|| format!("{k} is required"))
    }

    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        self.get(k)
            .map(|v| v.parse().map_err(|_| format!("{k}: {v:?} is not a number")))
            .unwrap_or(Ok(default))
    }
}

enum Fail {
    Usage(String),
    Failed(String),
}

impl From<String> for Fail {
    fn from(s: String) -> Self {
        Fail::Usage(s)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprint!("{HELP}");
        return ExitCode::from(2);
    };
    let rest = &args[1..];
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        return help(Some(cmd));
    }
    let result = match cmd {
        "help" | "--help" | "-h" => return help(rest.first().map(String::as_str)),
        "synth" => synth(rest),
        "validate" => validate(rest),
        "score" => score(rest),
        "compare" => compare(rest),
        "gate" => gate_cmd(rest),
        "calibrate" => calibrate(rest),
        "run" => run_cmd(rest),
        other => Err(Fail::Usage(format!("unknown command {other:?}"))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail::Usage(e)) => {
            eprintln!("ocr-eval {cmd}: {}", e.trim_end());
            eprintln!("run `ocr-eval help {cmd}` for usage");
            ExitCode::from(2)
        }
        Err(Fail::Failed(e)) => {
            eprintln!("ocr-eval {cmd}: {}", e.trim_end());
            ExitCode::from(1)
        }
    }
}

fn help(cmd: Option<&str>) -> ExitCode {
    let text = match cmd {
        Some("synth") => HELP_SYNTH,
        Some("validate") => HELP_VALIDATE,
        Some("score") => HELP_SCORE,
        Some("compare") => HELP_COMPARE,
        Some("gate") => HELP_GATE,
        Some("calibrate") => HELP_CALIBRATE,
        Some("run") => HELP_RUN,
        _ => HELP,
    };
    print!("{text}");
    ExitCode::SUCCESS
}

fn synth(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(
        rest,
        &["--golden", "--no-symbols", "--compact"],
        &[
            "--out",
            "--count",
            "--seed",
            "--dpi",
            "--select",
            "--round",
            "--scripts",
            "--layouts",
        ],
    )?;
    let out = PathBuf::from(a.need("--out")?);
    let (mut count, seed, dpi) = (
        a.num("--count", 20usize)?,
        a.num("--seed", 1u64)?,
        a.num("--dpi", 200.0f64)?,
    );
    let round: Option<i32> = a
        .get("--round")
        .map(|v| v.parse().map_err(|_| format!("--round: {v:?}")))
        .transpose()?;
    let select: Option<Vec<usize>> = a
        .get("--select")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().parse::<usize>().ok().filter(|&n| n >= 1))
                .collect::<Option<Vec<_>>>()
        })
        .map(|v| v.ok_or("--select takes 1-based page numbers such as 1,7,12".to_string()))
        .transpose()?;
    if let Some(sel) = &select {
        count = count.max(sel.iter().copied().max().unwrap_or(0));
    }
    std::fs::create_dir_all(&out)
        .map_err(|e| Fail::Failed(format!("cannot create {}: {e}", out.display())))?;
    let lib = FontLibrary::load_default();
    if lib.fonts.is_empty() {
        return Err(Fail::Failed(
            "no fonts found (set WELLFRIEND_OCR_SYNTH_FONT_DIR)".into(),
        ));
    }
    let scripts = a
        .get("--scripts")
        .map(|v| list(v, "--scripts", synth_script))
        .transpose()?;
    let layouts = a
        .get("--layouts")
        .map(|v| list(v, "--layouts", synth_layout))
        .transpose()?;
    let specs = match (scripts, layouts) {
        (None, None) => standard_set(count, seed, dpi, &lib),
        (scripts, layouts) => script_set(
            count,
            seed,
            dpi,
            &scripts.unwrap_or(vec![SynthScript::Latin]),
            &layouts.unwrap_or(Layout::ALL.to_vec()),
        ),
    };
    let chosen: Vec<usize> = match &select {
        Some(sel) => sel.iter().map(|n| n - 1).collect(),
        None => (0..count).collect(),
    };
    let golden = a.has("--golden");
    let doc_opts = SynthDocOptions {
        decimals: round,
        symbols: !a.has("--no-symbols"),
        compact: a.has("--compact"),
    };
    let failures: Vec<String> = chosen
        .par_iter()
        .filter_map(|&i| {
            let stem = format!("{}-{:04}", if golden { "synth" } else { "page" }, i + 1);
            match generate(&specs[i], &lib) {
                Some(page) => {
                    let written = if golden {
                        write_synth_doc(&page, &out, &stem, doc_opts)
                    } else {
                        write_page(&page, &out, &stem)
                    };
                    written.err().map(|e| format!("{stem}: {e}"))
                }
                None => Some(format!("{stem}: no font for {:?}", specs[i].script)),
            }
        })
        .collect();
    for f in &failures {
        eprintln!("{f}");
    }
    println!(
        "wrote {} pages to {}",
        chosen.len() - failures.len(),
        out.display()
    );
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Fail::Failed(format!("{} pages failed", failures.len())))
    }
}

fn list<T>(v: &str, flag: &str, one: fn(&str) -> Option<T>) -> Result<Vec<T>, Fail> {
    let items: Option<Vec<T>> = v.split(',').map(|x| one(x.trim())).collect();
    match items {
        Some(items) if !items.is_empty() => Ok(items),
        _ => Err(Fail::Usage(format!("{flag}: {v:?}"))),
    }
}

fn synth_script(v: &str) -> Option<SynthScript> {
    Some(match v {
        "latin" | "en" => SynthScript::Latin,
        "ru" => SynthScript::Russian,
        "uk" => SynthScript::Ukrainian,
        "sr" => SynthScript::Serbian,
        "hi" | "deva" => SynthScript::Devanagari,
        "ar" | "arab" => SynthScript::Arabic,
        _ => return None,
    })
}

fn synth_layout(v: &str) -> Option<Layout> {
    Some(match v {
        "single" => Layout::SingleColumn,
        "two" => Layout::TwoColumns,
        "ruled" => Layout::RuledTable,
        "borderless" => Layout::BorderlessTable,
        "form" => Layout::Form,
        "short" => Layout::Short,
        "list" => Layout::WordList,
        "wordtable" => Layout::WordTable,
        "labelform" => Layout::LabelForm,
        _ => return None,
    })
}

fn load_set(a: &Args) -> Result<GoldenSet, Fail> {
    GoldenSet::load(Path::new(a.need("--truth")?)).map_err(|e| Fail::Usage(e.to_string()))
}

fn options(a: &Args) -> Result<ScoreOptions, Fail> {
    let mut o = ScoreOptions {
        case_fold: a.has("--case-fold"),
        iou_threshold: a.num("--iou", 0.5f32)?,
        ..Default::default()
    };
    if !(o.iou_threshold > 0.0 && o.iou_threshold <= 1.0) {
        return Err(Fail::Usage("--iou must be in (0, 1]".into()));
    }
    if let Some(k) = a.get("--key-fields") {
        o.key_fields = k
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    Ok(o)
}

/// `--pred DIR` (canonical) or `--mock`; `None` when neither is given.
fn prediction_source(a: &Args) -> Result<Option<PredictionSource>, Fail> {
    match (a.get("--pred"), a.has("--mock")) {
        (Some(_), true) => Err(Fail::Usage("give --pred or --mock, not both".into())),
        (Some(dir), false) => {
            let label = a.get("--label").map(str::to_string).unwrap_or_else(|| {
                Path::new(dir)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "engine".into())
            });
            if !Path::new(dir).is_dir() {
                return Err(Fail::Usage(format!("--pred {dir}: not a directory")));
            }
            Ok(Some(PredictionSource::Engine(EngineSource {
                label,
                kind: SourceKind::Canonical,
                dir: dir.into(),
            })))
        }
        (None, true) => Ok(Some(PredictionSource::Mock)),
        (None, false) => Ok(None),
    }
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), Fail> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| Fail::Failed(format!("{}: {e}", parent.display())))?;
    }
    let mut json = serde_json::to_string_pretty(value).map_err(|e| Fail::Failed(e.to_string()))?;
    json.push('\n');
    std::fs::write(path, json).map_err(|e| Fail::Failed(format!("{}: {e}", path.display())))
}

fn warn_stray(set: &GoldenSet, source: &PredictionSource) {
    if let PredictionSource::Engine(e) = source {
        for s in run::stray_predictions(set, &e.dir) {
            eprintln!(
                "warning: {} has {s}, which matches no golden document",
                e.dir.display()
            );
        }
    }
}

fn print_report(r: &Report, buckets: &[String]) {
    let default: Vec<String> = std::iter::once("all".to_string())
        .chain(
            ["clean", "average", "hard"]
                .iter()
                .map(|d| format!("difficulty:{d}")),
        )
        .filter(|b| r.buckets.contains_key(b))
        .collect();
    let chosen = if buckets.is_empty() {
        &default
    } else {
        buckets
    };
    let cols: Vec<(String, Option<&ocr_eval::score::Summary>)> = chosen
        .iter()
        .map(|b| (b.clone(), r.buckets.get(b)))
        .collect();
    println!("engine: {}", r.engine);
    print!("{}", format_table(&cols));
    let missing = r.documents.iter().filter(|d| d.missing_prediction).count();
    if missing > 0 {
        println!("{missing} documents had no prediction and scored as empty");
    }
}

fn score(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(
        rest,
        &["--mock", "--case-fold"],
        &[
            "--truth",
            "--pred",
            "--label",
            "--out",
            "--bucket",
            "--iou",
            "--key-fields",
        ],
    )?;
    let set = load_set(&a)?;
    let opts = options(&a)?;
    let source =
        prediction_source(&a)?.ok_or_else(|| Fail::Usage("give --pred DIR or --mock".into()))?;
    warn_stray(&set, &source);
    let report = run::score_set(&set, &source, &source.label(), &opts).map_err(Fail::Usage)?;
    print_report(&report, &a.all("--bucket"));
    if let Some(out) = a.get("--out") {
        write_json(Path::new(out), &report)?;
        println!("report written to {out}");
    }
    Ok(())
}

fn compare(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(
        rest,
        &["--mock", "--case-fold"],
        &[
            "--truth",
            "--pred",
            "--label",
            "--baseline",
            "--out",
            "--bucket",
            "--iou",
            "--key-fields",
        ],
    )?;
    let set = load_set(&a)?;
    let opts = options(&a)?;
    let mut sources: Vec<PredictionSource> = prediction_source(&a)?.into_iter().collect();
    for b in a.all("--baseline") {
        sources.push(PredictionSource::Engine(EngineSource::parse(&b)?));
    }
    if sources.is_empty() {
        return Err(Fail::Usage(
            "nothing to compare: give --pred/--mock and/or --baseline KIND:DIR".into(),
        ));
    }
    let mut labels: Vec<String> = Vec::new();
    let mut reports = Vec::new();
    for s in &sources {
        let mut label = s.label();
        let mut n = 2;
        while labels.contains(&label) {
            label = format!("{}-{n}", s.label());
            n += 1;
        }
        labels.push(label.clone());
        warn_stray(&set, s);
        reports.push(run::score_set(&set, s, &label, &opts).map_err(Fail::Usage)?);
    }
    let buckets = a.all("--bucket");
    let buckets = if buckets.is_empty() {
        vec!["all".to_string()]
    } else {
        buckets
    };
    for b in &buckets {
        println!("bucket: {b}");
        let cols: Vec<_> = reports
            .iter()
            .map(|r| (r.engine.clone(), r.buckets.get(b)))
            .collect();
        print!("{}", format_table(&cols));
        for r in &reports {
            let missing = r.documents.iter().filter(|d| d.missing_prediction).count();
            if missing > 0 {
                println!(
                    "{}: {missing} of {} documents had no prediction and scored as empty",
                    r.engine,
                    r.documents.len()
                );
            }
        }
    }
    if let Some(out) = a.get("--out") {
        let dir = Path::new(out);
        for r in &reports {
            write_json(&dir.join(format!("{}.report.json", r.engine)), r)?;
        }
        let table: BTreeMap<String, BTreeMap<String, ocr_eval::score::Summary>> = reports
            .iter()
            .map(|r| {
                (
                    r.engine.clone(),
                    r.buckets
                        .iter()
                        .filter(|(k, _)| !k.contains('/'))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                )
            })
            .collect();
        write_json(
            &dir.join("comparison.json"),
            &serde_json::json!({ "format": "wellfriend-ocr-eval-comparison", "version": 1, "engines": table }),
        )?;
        println!("reports written to {out}");
    }
    Ok(())
}

fn read_report(path: &str) -> Result<Report, Fail> {
    let bytes = std::fs::read(path).map_err(|e| Fail::Usage(format!("{path}: {e}")))?;
    Report::from_json(&bytes).map_err(|e| Fail::Usage(format!("{path}: {e}")))
}

fn gate_cmd(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(
        rest,
        &["--no-floors", "--verbose"],
        &["--baseline", "--candidate", "--tolerances", "--json"],
    )?;
    let baseline = read_report(a.need("--baseline")?)?;
    let candidate = read_report(a.need("--candidate")?)?;
    let tol = match a.get("--tolerances") {
        Some(p) => {
            Tolerances::from_json(&std::fs::read(p).map_err(|e| Fail::Usage(format!("{p}: {e}")))?)
                .map_err(Fail::Usage)?
        }
        None => Tolerances::default_file(),
    };
    let outcome = gate::run(&baseline, &candidate, &tol, !a.has("--no-floors"));
    print!("{}", outcome.render(a.has("--verbose")));
    if let Some(p) = a.get("--json") {
        write_json(Path::new(p), &outcome)?;
    }
    if outcome.passed() {
        Ok(())
    } else {
        Err(Fail::Failed(format!(
            "{} checks failed",
            outcome.failures().count()
        )))
    }
}

fn calibrate(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(
        rest,
        &["--mock", "--case-fold"],
        &["--truth", "--pred", "--label", "--out", "--bins", "--iou"],
    )?;
    let set = load_set(&a)?;
    let opts = options(&a)?;
    let out = a.need("--out")?.to_string();
    let bins = a.num("--bins", 10usize)?.max(1);
    let source =
        prediction_source(&a)?.ok_or_else(|| Fail::Usage("give --pred DIR or --mock".into()))?;
    let samples = run::calibration_samples(&set, &source, &opts).map_err(Fail::Usage)?;
    let table = ocr_eval::calibrate::fit(
        &samples,
        bins,
        run::calibration_metadata(&set, &source, &opts),
    )
    .map_err(Fail::Failed)?;
    let m = &table.metadata;
    let f = |k: &str| {
        m.get(k)
            .and_then(serde_json::Value::as_f64)
            .map(|v| format!("{v:.4}"))
            .unwrap_or_else(|| "n/a".into())
    };
    println!(
        "samples {} (correct {}), {} breakpoints",
        m["samples"],
        m["positives"],
        table.breakpoints.len()
    );
    println!(
        "ECE before {}  after {}  (held-out fifth: before {}  after {})",
        f("ece_before"),
        f("ece_after"),
        f("holdout_ece_before"),
        f("holdout_ece_after")
    );
    write_json(Path::new(&out), &table)?;
    println!("calibration table written to {out}");
    Ok(())
}

fn run_cmd(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(
        rest,
        &["--case-fold"],
        &[
            "--truth",
            "--out",
            "--engine-cmd",
            "--report",
            "--label",
            "--bucket",
            "--iou",
            "--key-fields",
        ],
    )?;
    let set = load_set(&a)?;
    let opts = options(&a)?;
    let out = PathBuf::from(a.need("--out")?);
    let mut failed = 0;
    if let Some(cmd) = a.get("--engine-cmd") {
        for r in run::run_engine(&set, cmd, &out).map_err(Fail::Usage)? {
            if !r.ok {
                failed += 1;
                eprintln!("{}: {}", r.id, r.message);
            }
        }
        println!(
            "ran the engine on {} documents ({failed} failed)",
            set.docs.len()
        );
    } else if !out.is_dir() {
        return Err(Fail::Usage(format!(
            "{}: no predictions (give --engine-cmd to produce them)",
            out.display()
        )));
    }
    let label = a.get("--label").unwrap_or("engine").to_string();
    let source = PredictionSource::Engine(EngineSource {
        label: label.clone(),
        kind: SourceKind::Canonical,
        dir: out,
    });
    warn_stray(&set, &source);
    let report = run::score_set(&set, &source, &label, &opts).map_err(Fail::Usage)?;
    print_report(&report, &a.all("--bucket"));
    if let Some(p) = a.get("--report") {
        write_json(Path::new(p), &report)?;
        println!("report written to {p}");
    }
    if failed > 0 {
        Err(Fail::Failed(format!(
            "the engine failed on {failed} documents"
        )))
    } else {
        Ok(())
    }
}

fn validate(rest: &[String]) -> Result<(), Fail> {
    let a = Args::parse(rest, &[], &["--truth"])?;
    let set = load_set(&a)?;
    let pages: usize = set.docs.iter().map(|d| d.expected.pages.len()).sum();
    let mut by_difficulty: BTreeMap<&str, usize> = BTreeMap::new();
    for d in &set.docs {
        *by_difficulty.entry(d.meta.difficulty.as_str()).or_default() += 1;
    }
    println!(
        "{}: {} documents, {pages} pages, {by_difficulty:?}",
        set.root.display(),
        set.docs.len()
    );
    Ok(())
}
