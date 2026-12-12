use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use doxray::Workspace;
use doxray::contracts::{Publication, SourceRole, Workflow};
use doxray::runtime::Runtime;
use doxray::service::{Service, serve_stdio, workflow_catalog};
use serde::Serialize;

const USAGE: &str = "\
Usage:
  doxray inspect <file>...
  doxray workflows
  doxray extraction-templates
  doxray compile-goal <instruction>
  doxray service-v1 <workspace>
  doxray serve-v1 <workspace> <loopback-address:port>  (requires feature http)
  doxray serve-workspaces-v1 <root> <loopback-address:port> <registry.json>  (requires feature http)
  doxray serve-cluster-v1 <shared-root> <loopback-address:port> <shared-registry.json> <node>  (requires feature http)
  doxray workspace-admin <registry.json> <update.json> (requires feature http)
  doxray workspace-erase <root> <registry.json> <tenant> <request-id> --offline-confirmed
  doxray mail-sync <workspace> <mailbox-config.json> (requires feature mailbox)
  doxray batch <root> <append N|seal|work N|status [cursor]|records N|exceptions N|publish|replicate N DEST>
  doxray batch <root> work-extract <partition> <key> <request.json> (requires feature providers)
  doxray batch <root> admit <delivery-key> <file>
  doxray batch <root> admit-zip <delivery-key> <archive> <expanded-byte-budget>
  doxray batch <root> admit-archive <delivery-key> <archive> <expanded-byte-budget>
  doxray batch <root> archive-status <delivery-key>
  doxray batch <root> archive-index
  doxray batch <root> configure-partitions <limits.json>
  doxray batch <root> reduce <job> <revision> <scratch> <scratch-bytes> <destination> (requires feature spill)
  doxray batch <root> extract <partition> <job> <request.json> (requires feature providers)
  doxray quorum <config.json> <initialize ROOT|work N|work-next [after]|records N|exceptions N|status [after]|publish|summary|index> (requires feature quorum on Unix)
  doxray quorum-dispatch <workspace-schedule.json> (requires feature quorum on Unix)
  doxray quorum-queue-eta <workspace-schedule.json> <assumed-native-slots> (requires feature quorum on Unix)
  doxray serve-quorum <config.json> <loopback-address:port> (requires quorum and http on Unix)
  doxray quorum <config.json> <scope|authorize PLAN MAX_CALLS MAX_SHARD_CALLS|extract N|export N NAME|usage|revoke> (requires quorum and providers)
  doxray quorum <config.json> extraction-field PARTITION OCCURRENCE RECORD FIELD (requires quorum and providers)
  doxray quorum <config.json> extraction-ocr-layout PARTITION OCCURRENCE RECORD (requires quorum and providers)
  doxray quorum <config.json> review-extraction PARTITION REVIEW.json (requires quorum and providers)
  doxray quorum <config.json> export-extraction-review PARTITION REVISION ARTIFACT (requires quorum and providers)
  doxray quorum <config.json> reduce-reviewed REVISIONS.json SCRATCH_BYTES DESTINATION (requires quorum and spill)
  doxray quorum <config.json> extraction-outbox PARTITION SUBSCRIBER [LIMIT] (requires quorum and providers)
  doxray quorum <config.json> extraction-outbox-ack PARTITION SUBSCRIBER CURSOR (requires quorum and providers)
  doxray quorum <config.json> <hold HOLD.json|erase REQUEST --offline-confirmed>
  doxray quorum <config.json> <backup N|verify-backup N>
  doxray quorum <config.json> repair-native N REPLICA_ID
  doxray quorum <config.json> maintain [after]
  doxray quorum <config.json> <maintain-indexes|maintain-pdf N OCCURRENCE WINDOW|maintain-shuffle REQUEST.json>
  doxray quorum <config.json> maintain-derived [cursor.json]
  doxray quorum <config.json> expire-backups REQUEST --offline-confirmed
  doxray quorum <config.json> repair-extraction N REPLICA_ID (requires providers)
  doxray quorum <config.json> archive-index
  doxray quorum <config.json> <pdf-plan N OCCURRENCE|pdf-status N OCCURRENCE|pdf-work N OCCURRENCE WINDOW|pdf-export N OCCURRENCE WINDOW>
  doxray quorum <config.json> pdf-password-scope
  doxray quorum <config.json> <shuffle-start BUCKETS SCRATCH_BYTES|shuffle-map NODE SIDE PARTITION|shuffle-reduce NODE BUCKET|shuffle-publish|shuffle-index|shuffle-export NODE BUCKET rows|lineage> (requires spill)
  doxray quorum <config.json> <shuffle-layout NODE BUCKET|shuffle-piece NODE BUCKET PIECE> (requires spill)
  doxray quorum <config.json> repair-shuffle NODE BUCKET REPLICA_ID (requires spill)
  doxray workspace <workspace> <command> [arguments]

Workspace commands:
  admit <delivery-key> [document|po] <file>
  receipts
  seal [document-analysis|invoice-po]
  start <delivery-key> [document-analysis|invoice-po]
  work|status|publish
  cancel|retry <fence>
  events [cursor]
  outbox <subscriber>
  ack <subscriber> <cursor>
  snapshot <new-directory>
  records <revision> [cursor]
  exceptions <revision> [cursor]
  inventory <occurrence>
  verify-zip <occurrence> <expanded-byte-budget>
  zip-rows <audit-id> [cursor]
  attach-zip-members <occurrence> <delivery-key> <ordinal>...
  export <revision> <artifact>
  report|evidence <revision>
  evidence-blocks <revision> <occurrence> [start]
  plan-extraction <delivery-key> <selection.json>  (requires feature providers)
  extract <delivery-key> <request.json>             (requires feature providers)
  extract-export <delivery-key> <artifact>
  extraction-field <delivery-key> <extraction-revision> <occurrence> <record> <field>
  job-work <delivery-key>                            (requires feature providers)
  job-pending                                        (requires feature providers)
  retire-exports <delivery-key>                      (requires feature providers)
  operator-summary [revision]
  redact <delivery-key> <extraction-revision> <request.json>  (requires feature providers)
  redacted-export <delivery-key> <redaction-id> [report|evidence] (requires feature providers)
  erase <request> --offline-confirmed
  revise <expected-revision> <delivery-key> <reason> <occurrence> <replacement-file> ...

Invoice preset shortcut: doxray invoice-po <workspace> <command> [arguments]";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("doxray: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.split_first() {
        #[cfg(all(unix, feature = "quorum"))]
        Some((command, [schedule])) if command == "quorum-dispatch" => {
            write_json(&doxray::partitioned::quorum::dispatch(Path::new(schedule))?)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(all(unix, feature = "quorum"))]
        Some((command, [schedule, slots])) if command == "quorum-queue-eta" => {
            let slots = slots.to_str().ok_or("invalid native slot count")?.parse()?;
            write_json(&doxray::partitioned::quorum::queue_eta(Path::new(schedule), slots)?)?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, [path])) if command == "compound-office-observe" => {
            doxray::native_office::child(Path::new(path), io::stdin().lock(), io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, [path])) if command == "legacy-xls-observe" => {
            write_json(&doxray::legacy_spreadsheet::read_biff(Path::new(path))?)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "providers")]
        Some((command, rest)) if command == "bench-10k" && rest.len() >= 4 => {
            let volume = Path::new(&rest[0]);
            let key_file = Path::new(&rest[1]);
            let or_key_file = Path::new(&rest[2]);
            let out_dir = Path::new(&rest[3]);
            let workers: usize = rest.get(4).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(28);
            let rpm: usize = rest.get(5).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(200);
            let socks = rest.get(6).and_then(|s| s.to_str()).unwrap_or("127.0.0.1:1085");
            let dec_model = rest.get(7).and_then(|s| s.to_str()).unwrap_or("perplexity/pplx-decider-v1.3:free");
            doxray::vision_direct::run_mixed_10k_dual_lane(volume, key_file, or_key_file, out_dir, workers, rpm, socks, dec_model)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "providers")]
        Some((command, rest)) if command == "prepare-hard-shards" && rest.len() >= 2 => {
            let volume = Path::new(&rest[0]);
            let out_root = Path::new(&rest[1]);
            let num_shards: usize = rest.get(2).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(3);
            let total_docs: usize = rest.get(3).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(5000);
            doxray::vision_direct::prepare_hard_shards(volume, out_root, num_shards, total_docs)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "providers")]
        Some((command, rest)) if command == "shard-hard-bench" && rest.len() >= 3 => {
            let shard_dir = Path::new(&rest[0]);
            let key_file = Path::new(&rest[1]);
            let out_file = Path::new(&rest[2]);
            let workers: usize = rest.get(3).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(12);
            let rpm: usize = rest.get(4).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(90);
            let socks = rest.get(5).and_then(|s| s.to_str()).unwrap_or("127.0.0.1:1080");
            let dec_key_file = rest.get(6).map(Path::new);
            let dec_model = rest.get(7).and_then(|s| s.to_str()).unwrap_or("perplexity/pplx-decider-v1.3:free");
            doxray::vision_direct::run_shard_hard_bench(shard_dir, key_file, out_file, workers, rpm, socks, dec_key_file, dec_model)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "providers")]
        Some((command, rest)) if command == "mega-bench" && rest.len() >= 3 => {
            let volume = Path::new(&rest[0]);
            let key_file = Path::new(&rest[1]);
            let out_dir = Path::new(&rest[2]);
            let workers: usize = rest.get(3).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(24);
            let rpm: usize = rest.get(4).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(180);
            let socks = rest.get(5).and_then(|s| s.to_str()).unwrap_or("127.0.0.1:1080");
            doxray::vision_direct::run_mega_60k_bench(volume, key_file, out_dir, workers, rpm, socks)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "providers")]
        Some((command, rest)) if command == "vision-bench" && rest.len() >= 3 => {
            let volume = Path::new(&rest[0]);
            let key_file = Path::new(&rest[1]);
            let out_dir = Path::new(&rest[2]);
            let sets: usize = rest.get(3).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(5);
            let workers: usize = rest.get(4).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(20);
            let rpm: usize = rest.get(5).and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(160);
            let socks = rest.get(6).and_then(|s| s.to_str()).unwrap_or("127.0.0.1:1080");
            doxray::vision_direct::run_vision_bench(volume, key_file, out_dir, sets, workers, rpm, socks)?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, paths)) if command == "inspect" && !paths.is_empty() => inspect(paths),
        Some((command, [])) if command == "workflows" => {
            write_json(&workflow_catalog())?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, [])) if command == "extraction-templates" => {
            write_json(&doxray::extraction::catalog())?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, [instruction])) if command == "compile-goal" => {
            let plan = instruction.to_str().and_then(|instruction| {
                doxray::business_workflow::compile_instruction(instruction, None)
            }).ok_or("instruction is outside the offline vocabulary; supply a typed plan or use the configured planner")?;
            write_json(&plan)?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, rest)) if command == "workspace" => workspace_command(rest, None),
        #[cfg(all(unix, feature = "quorum", feature = "http"))]
        Some((command, [config, address])) if command == "serve-quorum" => {
            let Some(address) = address.to_str().and_then(|text| text.parse().ok()) else {
                return Ok(usage());
            };
            let operator = std::env::var("DOXRAY_HTTP_TOKEN")?;
            let reader = std::env::var("DOXRAY_HTTP_READER_TOKEN").ok();
            doxray::partitioned::serve_quorum(
                Path::new(config),
                address,
                &operator,
                reader.as_deref(),
            )?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "mailbox")]
        Some((command, [root, config])) if command == "mail-sync" => {
            let workspace = Workspace::open(Path::new(root))?;
            write_json(&doxray::mailbox::sync(&workspace, Path::new(config))?)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(all(unix, feature = "quorum"))]
        Some((command, [config, action, args @ ..])) if command == "quorum" => {
            let cluster = doxray::partitioned::quorum::Coordinator::open(Path::new(config))?;
            match (action.to_str(), args) {
                (Some("hold"), [hold]) => {
                    write_json(&cluster.change_hold(read_extraction_request(Path::new(hold))?)?)?;
                }
                (Some("backup" | "verify-backup"), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    let backup = if action == "backup" {
                        cluster.backup_native(partition)?
                    } else {
                        cluster.verify_backup(partition)?
                    };
                    write_json(&backup)?;
                }
                (Some("repair-native"), [partition, replica]) => {
                    let (Some(partition), Some(replica)) =
                        (positive_number(partition), replica.to_str())
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.repair_native(partition, replica)?)?;
                }
                (Some("erase"), [request, confirmed]) if confirmed == "--offline-confirmed" => {
                    let Some(request) = request.to_str() else {
                        return Ok(usage());
                    };
                    write_json(&cluster.erase(request)?)?;
                }
                (Some("expire-backups"), [request, confirmed])
                    if confirmed == "--offline-confirmed" =>
                {
                    let Some(request) = request.to_str() else {
                        return Ok(usage());
                    };
                    write_json(&cluster.expire_backups(request)?)?;
                }
                #[cfg(feature = "providers")]
                (Some("scope"), []) => write_json(&cluster.extraction_scope()?)?,
                #[cfg(feature = "providers")]
                (Some("authorize"), [plan, calls, shard_calls]) => {
                    let (Some(calls), Some(shard_calls)) = (
                        calls.to_str().and_then(|value| value.parse().ok()),
                        shard_calls.to_str().and_then(|value| value.parse().ok()),
                    ) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.authorize_extraction(
                        read_extraction_request(Path::new(plan))?,
                        calls,
                        shard_calls,
                    )?)?;
                }
                #[cfg(feature = "providers")]
                (Some("extract"), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.extract(partition)?)?;
                }
                #[cfg(feature = "providers")]
                (Some("export"), [partition, artifact]) => {
                    let (Some(partition), Some(artifact)) =
                        (positive_number(partition), artifact.to_str())
                    else {
                        return Ok(usage());
                    };
                    cluster.export_extraction(partition, artifact, io::stdout().lock())?;
                }
                #[cfg(feature = "providers")]
                (Some("extraction-field"), [partition, occurrence, record, field]) => {
                    let (Some(partition), Some(occurrence), Some(record), Some(field)) = (
                        positive_number(partition), positive_number(occurrence),
                        record.to_str().and_then(|value| value.parse().ok()), field.to_str(),
                    ) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.extraction_field(partition, occurrence, record, field)?)?;
                }
                #[cfg(feature = "providers")]
                (Some("extraction-ocr-layout"), [partition, occurrence, record]) => {
                    let (Some(partition), Some(occurrence), Some(record)) = (
                        positive_number(partition),
                        positive_number(occurrence),
                        record.to_str().and_then(|value| value.parse().ok()),
                    ) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.extraction_ocr_layout_status(
                        partition, occurrence, record,
                    )?)?;
                }
                #[cfg(feature = "providers")]
                (Some("review-extraction"), [partition, request]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.review_extraction(
                        partition, read_extraction_request(Path::new(request))?,
                    )?)?;
                }
                #[cfg(feature = "providers")]
                (Some("export-extraction-review"), [partition, revision, artifact]) => {
                    let (Some(partition), Some(revision), Some(artifact)) = (
                        positive_number(partition), positive_number(revision), artifact.to_str(),
                    ) else {
                        return Ok(usage());
                    };
                    cluster.export_extraction_review(
                        partition, revision, artifact, io::stdout().lock(),
                    )?;
                }
                #[cfg(feature = "providers")]
                (Some("extraction-outbox"), [partition, subscriber, rest @ ..]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    let Some(subscriber) = subscriber.to_str() else {
                        return Ok(usage());
                    };
                    let limit = match rest {
                        [] => 64,
                        [limit] => limit
                            .to_str()
                            .and_then(|value| value.parse::<usize>().ok())
                            .filter(|limit| (1..=1024).contains(limit))
                            .unwrap_or(0),
                        _ => return Ok(usage()),
                    };
                    if limit == 0 {
                        return Ok(usage());
                    }
                    write_json(&cluster.extraction_outbox(partition, subscriber, limit)?)?;
                }
                #[cfg(feature = "providers")]
                (Some("extraction-outbox-ack"), [partition, subscriber, cursor]) => {
                    let (Some(partition), Some(subscriber), Some(cursor)) = (
                        positive_number(partition),
                        subscriber.to_str(),
                        cursor.to_str(),
                    ) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.acknowledge_extraction(partition, subscriber, cursor)?)?;
                }
                #[cfg(feature = "providers")]
                (Some("usage"), []) => write_json(&cluster.extraction_usage()?)?,
                #[cfg(feature = "providers")]
                (Some("repair-extraction"), [partition, replica]) => {
                    let (Some(partition), Some(replica)) =
                        (positive_number(partition), replica.to_str())
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.repair_extraction(partition, replica)?)?;
                }
                #[cfg(feature = "providers")]
                (Some("revoke"), []) => {
                    cluster.revoke_extraction()?;
                    write_json(&serde_json::json!({"revoked":true}))?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-start"), [buckets, bytes]) => {
                    let (Some(buckets), Some(bytes)) =
                        (positive_number(buckets), positive_number(bytes))
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.start_shuffle(buckets, bytes)?)?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-map"), [node, side, producer]) => {
                    let (Some(node), Some(side @ ("left" | "right")), Some(producer)) =
                        (node.to_str(), side.to_str(), positive_number(producer))
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.shuffle_map(node, side == "right", producer)?)?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-reduce"), [node, bucket]) => {
                    let (Some(node), Some(bucket)) = (node.to_str(), positive_number(bucket))
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.shuffle_reduce(node, bucket)?)?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-layout"), [node, bucket]) => {
                    let (Some(node), Some(bucket)) = (node.to_str(), positive_number(bucket))
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.shuffle_layout(node, bucket)?)?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-piece"), [node, bucket, piece]) => {
                    let (Some(node), Some(bucket), Some(piece)) = (
                        node.to_str(),
                        positive_number(bucket),
                        positive_number(piece).and_then(|value| usize::try_from(value).ok()),
                    ) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.shuffle_piece(node, bucket, piece)?)?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-publish"), []) => write_json(&cluster.publish_shuffle()?)?,
                #[cfg(feature = "spill")]
                (Some("repair-shuffle"), [node, bucket, replica]) => {
                    let (Some(node), Some(bucket), Some(replica)) =
                        (node.to_str(), positive_number(bucket), replica.to_str())
                    else {
                        return Ok(usage());
                    };
                    write_json(&cluster.repair_shuffle_bucket(node, bucket, replica)?)?;
                }
                #[cfg(feature = "spill")]
                (Some("maintain-shuffle"), [request]) => {
                    write_json(
                        &cluster.maintain_shuffle(read_extraction_request(Path::new(request))?)?,
                    )?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-index"), []) => {
                    cluster.shuffle_index(io::stdout().lock())?;
                }
                #[cfg(feature = "spill")]
                (Some("shuffle-export"), [node, bucket, kind]) => {
                    let (Some(node), Some(bucket), Some(kind @ ("rows" | "lineage"))) =
                        (node.to_str(), positive_number(bucket), kind.to_str())
                    else {
                        return Ok(usage());
                    };
                    cluster.shuffle_export(node, bucket, kind == "lineage", io::stdout().lock())?;
                }
                #[cfg(feature = "spill")]
                (Some("reduce-all"), [bytes, destination]) => {
                    let Some(bytes) = positive_number(bytes) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.reduce_all(bytes, Path::new(destination))?)?;
                }
                #[cfg(feature = "spill")]
                (Some("reduce-reviewed"), [revisions, bytes, destination]) => {
                    let Some(bytes) = positive_number(bytes) else {
                        return Ok(usage());
                    };
                    let revisions = read_extraction_request(Path::new(revisions))?;
                    write_json(&cluster.reduce_reviewed(
                        &revisions, bytes, Path::new(destination),
                    )?)?;
                }
                (Some("initialize"), [root]) => {
                    let batch = doxray::partitioned::Batch::open(Path::new(root))?;
                    write_json(&cluster.initialize(&batch)?)?;
                }
                (Some("work"), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    write_json(&cluster.work(partition)?)?;
                }
                (Some("pdf-password-scope"), []) => write_json(&cluster.pdf_password_scope()?)?,
                (Some("pdf-plan" | "pdf-status"), [partition, occurrence]) => {
                    let (Some(partition), Some(occurrence)) =
                        (positive_number(partition), positive_number(occurrence))
                    else {
                        return Ok(usage());
                    };
                    if action == "pdf-plan" {
                        write_json(&cluster.plan_pdf_windows(partition, occurrence)?)?;
                    } else {
                        write_json(&cluster.pdf_window_status(partition, occurrence)?)?;
                    }
                }
                (
                    Some("pdf-work" | "pdf-export" | "maintain-pdf"),
                    [partition, occurrence, window],
                ) => {
                    let (Some(partition), Some(occurrence), Some(window)) = (
                        positive_number(partition),
                        positive_number(occurrence),
                        positive_number(window).and_then(|value| usize::try_from(value).ok()),
                    ) else {
                        return Ok(usage());
                    };
                    if action == "pdf-work" {
                        write_json(&cluster.work_pdf_window(partition, occurrence, window)?)?;
                    } else if action == "maintain-pdf" {
                        write_json(&cluster.maintain_pdf_window(partition, occurrence, window)?)?;
                    } else {
                        cluster.export_pdf_window(
                            partition,
                            occurrence,
                            window,
                            io::stdout().lock(),
                        )?;
                    }
                }
                (Some(action @ ("records" | "exceptions")), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    if action == "exceptions" {
                        cluster.exceptions(partition, io::stdout().lock())?;
                    } else {
                        cluster.records(partition, io::stdout().lock())?;
                    }
                }
                (Some("publish"), []) => write_json(&cluster.publish()?)?,
                (Some("summary"), []) => write_json(&cluster.summary()?)?,
                (Some("index"), []) => {
                    cluster.index(io::stdout().lock())?;
                }
                (Some("archive-index"), []) => {
                    cluster.archive_index(io::stdout().lock())?;
                }
                (Some("status" | "work-next"), after) if after.len() <= 1 => {
                    let after = after
                        .first()
                        .map(|value| {
                            value
                                .to_str()
                                .and_then(|value| value.parse().ok())
                                .ok_or("invalid partition offset")
                        })
                        .transpose()?
                        .unwrap_or(0);
                    if action == "status" {
                        write_json(&cluster.status(after, 64)?)?;
                    } else {
                        write_json(&cluster.work_next(after, 64)?)?;
                    }
                }
                (Some("maintain"), after) if after.len() <= 1 => {
                    let after = after
                        .first()
                        .map(|value| {
                            value
                                .to_str()
                                .and_then(|value| value.parse().ok())
                                .ok_or("invalid maintenance offset")
                        })
                        .transpose()?
                        .unwrap_or(0);
                    write_json(&cluster.maintain(after, 8)?)?;
                }
                (Some("maintain-indexes"), []) => write_json(&cluster.maintain_indexes()?)?,
                (Some("maintain-derived"), cursor) if cursor.len() <= 1 => {
                    let cursor = cursor
                        .first()
                        .map(|path| read_extraction_request(Path::new(path)))
                        .transpose()?
                        .unwrap_or_default();
                    write_json(&cluster.maintain_derived(cursor, 8)?)?;
                }
                _ => return Ok(usage()),
            }
            Ok(ExitCode::SUCCESS)
        }
        Some((command, [root, action, args @ ..])) if command == "batch" => {
            let batch = doxray::partitioned::Batch::open(Path::new(root))?;
            match (action.to_str(), args) {
                (Some("configure-partitions"), [limits]) => {
                    write_json(
                        &batch.configure_partitions(read_extraction_request(Path::new(limits))?)?,
                    )?;
                }
                (Some("admit"), [key, source]) => {
                    let Some(key) = key.to_str() else {
                        return Ok(usage());
                    };
                    write_json(&batch.admit(key, Path::new(source))?)?;
                }
                (Some("admit-zip" | "admit-archive"), [key, source, budget]) => {
                    let (Some(key), Some(budget)) = (key.to_str(), positive_number(budget)) else {
                        return Ok(usage());
                    };
                    let path = Path::new(source);
                    let archive = if action == "admit-zip" {
                        batch.admit_archive(key, path, budget)?
                    } else {
                        batch.admit_container(key, path, budget)?
                    };
                    write_json(&archive)?;
                }
                (Some("archive-status"), [key]) => {
                    let Some(key) = key.to_str() else {
                        return Ok(usage());
                    };
                    write_json(&batch.archive_status(key)?)?;
                }
                (Some("archive-index"), []) => {
                    batch.archive_index(io::stdout().lock())?;
                }
                (Some("append"), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    write_json(&batch.append(partition)?)?;
                }
                (Some("seal"), []) => write_json(&batch.seal()?)?,
                (Some("work"), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    write_json(&batch.work(partition)?)?;
                }
                (Some("status"), cursor) if cursor.len() <= 1 => {
                    let cursor = cursor
                        .first()
                        .map(|text| text.to_str().ok_or("invalid cursor"))
                        .transpose()?;
                    write_json(&batch.status(cursor, 64)?)?;
                }
                (Some(action @ ("records" | "exceptions")), [partition]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    if action == "exceptions" {
                        batch.stream_exceptions(partition, io::stdout().lock())?;
                    } else {
                        batch.stream_records(partition, io::stdout().lock())?;
                    }
                }
                (Some("publish"), []) => write_json(&batch.publish()?)?,
                (Some("replicate"), [partition, destination]) => {
                    let Some(partition) = positive_number(partition) else {
                        return Ok(usage());
                    };
                    write_json(&batch.replicate(partition, Path::new(destination))?)?;
                }
                #[cfg(feature = "providers")]
                (Some("extract"), [partition, key, request]) => {
                    let (Some(partition), Some(key)) = (positive_number(partition), key.to_str())
                    else {
                        return Ok(usage());
                    };
                    write_json(&batch.extract(
                        partition,
                        key,
                        read_extraction_request(Path::new(request))?,
                    )?)?;
                }
                #[cfg(feature = "providers")]
                (Some("work-extract"), [partition, key, request]) => {
                    let (Some(partition), Some(key)) = (positive_number(partition), key.to_str())
                    else {
                        return Ok(usage());
                    };
                    let (native_ns, extraction) = batch.work_and_extract(
                        partition, key, read_extraction_request(Path::new(request))?,
                    )?;
                    write_json(&serde_json::json!({"native_ns": native_ns, "extraction": extraction}))?;
                }
                #[cfg(feature = "spill")]
                (Some("reduce"), [job, revision, scratch, budget, destination]) => {
                    let (Some(job), Some(revision), Some(budget)) = (
                        job.to_str(),
                        positive_number(revision),
                        positive_number(budget),
                    ) else {
                        return Ok(usage());
                    };
                    write_json(&batch.reduce(
                        job,
                        revision,
                        Path::new(scratch),
                        budget,
                        Path::new(destination),
                    )?)?;
                }
                _ => return Ok(usage()),
            }
            Ok(ExitCode::SUCCESS)
        }
        Some((command, rest)) if command == "invoice-po" => {
            workspace_command(rest, Some(Workflow::InvoicePo))
        }
        Some((command, [root])) if command == "service-v1" => {
            let workspace = Workspace::open(Path::new(root))?;
            serve_stdio(
                &Service::open(&workspace)?,
                io::stdin().lock(),
                io::stdout().lock(),
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, [root])) if command == "mcp-stdio" => {
            let workspace = Workspace::open(Path::new(root))?;
            doxray::mcp::serve_stdio(&workspace)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "http")]
        Some((command, [root, address])) if command == "serve-v1" => {
            let Some(address) = address.to_str().and_then(|address| address.parse().ok()) else {
                return Ok(usage());
            };
            let token = std::env::var("DOXRAY_HTTP_TOKEN")?;
            doxray::http::serve(Path::new(root), address, &token)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "http")]
        Some((command, [root, address, registry])) if command == "serve-workspaces-v1" => {
            let Some(address) = address.to_str().and_then(|address| address.parse().ok()) else {
                return Ok(usage());
            };
            doxray::http::serve_workspaces(Path::new(root), address, Path::new(registry))?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "http")]
        Some((command, [root, address, registry, node])) if command == "serve-cluster-v1" => {
            let Some(address) = address.to_str().and_then(|address| address.parse().ok()) else {
                return Ok(usage());
            };
            let Some(node) = node.to_str() else {
                return Ok(usage());
            };
            doxray::http::serve_cluster(Path::new(root), address, Path::new(registry), node)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "http")]
        Some((command, [registry, update])) if command == "workspace-admin" => {
            let command = read_extraction_request(Path::new(update))?;
            doxray::enterprise::update(Path::new(registry), command)?;
            write_json(&serde_json::json!({"saved": true}))?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "http")]
        Some((command, [root, registry, tenant, request, confirm]))
            if command == "workspace-erase" && confirm == "--offline-confirmed" =>
        {
            let (Some(tenant), Some(request)) = (tenant.to_str(), request.to_str()) else {
                return Ok(usage());
            };
            write_json(&doxray::enterprise::erase(
                Path::new(root),
                Path::new(registry),
                tenant,
                request,
            )?)?;
            Ok(ExitCode::SUCCESS)
        }
        Some((command, _)) if command == "--help" || command == "-h" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        _ => Ok(usage()),
    }
}

fn inspect(args: &[OsString]) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut output = io::stdout().lock();
    let mut failed = false;
    for (index, path) in args.iter().enumerate() {
        let inspection = doxray::inspect_source(index as u64 + 1, Path::new(path));
        failed |= inspection.status == doxray::Status::Failed;
        serde_json::to_writer(&mut output, &inspection)?;
        writeln!(output)?;
    }
    output.flush()?;
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn workspace_command(
    args: &[OsString],
    preset: Option<Workflow>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let [root, command, arguments @ ..] = args else {
        return Ok(usage());
    };
    let open = || Workspace::open(Path::new(root));
    match (command.to_str(), arguments) {
        (Some("admit"), [key, file]) => {
            let Some(key) = key.to_str() else {
                return Ok(usage());
            };
            return admit(&open()?, key, SourceRole::Document, Path::new(file));
        }
        (Some("admit"), [key, role, file]) => {
            let (Some(key), Some(role)) = (key.to_str(), role.to_str()) else {
                return Ok(usage());
            };
            let role = match role {
                "document" => SourceRole::Document,
                "po" => SourceRole::PurchaseOrders,
                _ => return Ok(usage()),
            };
            return admit(&open()?, key, role, Path::new(file));
        }
        (Some("receipts"), []) => write_json(&open()?.receipts()?)?,
        (Some("seal"), args) => {
            let Some(workflow) = select_workflow(preset, args) else {
                return Ok(usage());
            };
            write_json(&open()?.seal_with(workflow)?)?;
        }
        (Some("start"), [key, args @ ..]) => {
            let (Some(key), Some(workflow)) = (key.to_str(), select_workflow(preset, args)) else {
                return Ok(usage());
            };
            write_json(&Runtime::open(&open()?)?.start_with(key, workflow)?)?;
        }
        (Some("status"), []) => write_json(&Runtime::open(&open()?)?.status()?)?,
        (Some("work"), []) => write_json(&Runtime::open(&open()?)?.work()?)?,
        (Some(command @ ("cancel" | "retry")), [fence]) => {
            let Some(fence) = fence.to_str().and_then(|text| text.parse().ok()) else {
                return Ok(usage());
            };
            let workspace = open()?;
            let runtime = Runtime::open(&workspace)?;
            if command == "cancel" {
                write_json(&runtime.cancel(fence)?)?;
            } else {
                write_json(&runtime.retry(fence)?)?;
            }
        }
        (Some("events"), cursors) if cursors.len() <= 1 => {
            let cursor = cursors.first().and_then(|cursor| cursor.to_str());
            if !cursors.is_empty() && cursor.is_none() {
                return Ok(usage());
            }
            write_json(&Runtime::open(&open()?)?.events(cursor, 64)?)?;
        }
        (Some("outbox"), [subscriber]) => {
            let Some(subscriber) = subscriber.to_str() else {
                return Ok(usage());
            };
            write_json(&Runtime::open(&open()?)?.outbox(subscriber, 64)?)?;
        }
        (Some("ack"), [subscriber, cursor]) => {
            let (Some(subscriber), Some(cursor)) = (subscriber.to_str(), cursor.to_str()) else {
                return Ok(usage());
            };
            write_json(&Runtime::open(&open()?)?.acknowledge(subscriber, cursor)?)?;
        }
        (Some("snapshot"), [destination]) => {
            write_json(&open()?.snapshot(Path::new(destination))?)?
        }
        #[cfg(any(feature = "http", feature = "providers"))]
        (Some("erase"), [_request]) => {
            return Err("workspace erasure requires --offline-confirmed".into());
        }
        #[cfg(any(feature = "http", feature = "providers"))]
        (Some("erase"), [request, flag])
            if flag.to_str() == Some("--offline-confirmed") =>
        {
            let Some(request) = request.to_str() else {
                return Ok(usage());
            };
            write_json(&open()?.erase_standalone(request)?)?;
        }
        (Some("operator-summary"), revision) if revision.len() <= 1 => {
            let revision = revision
                .first()
                .map(|value| {
                    value
                        .to_str()
                        .and_then(|value| value.parse().ok())
                        .ok_or("invalid revision")
                })
                .transpose()?;
            write_json(&open()?.operator_summary(revision)?)?;
        }
        (Some("verify-zip"), [occurrence, budget]) => {
            let (Some(occurrence), Some(budget)) =
                (positive_number(occurrence), positive_number(budget))
            else {
                return Ok(usage());
            };
            write_json(&doxray::archive::verify_zip(&open()?, occurrence, budget)?)?;
        }
        (Some("zip-rows"), [audit, cursors @ ..]) if cursors.len() <= 1 => {
            let Some(audit) = audit.to_str() else {
                return Ok(usage());
            };
            let cursor = cursors.first().and_then(|cursor| cursor.to_str());
            if !cursors.is_empty() && cursor.is_none() {
                return Ok(usage());
            }
            write_json(&doxray::archive::rows(&open()?, audit, cursor, 64)?)?;
        }
        (Some("attach-zip-members"), [occurrence, key, ordinals @ ..]) => {
            let (Some(occurrence), Some(key)) = (positive_number(occurrence), key.to_str()) else {
                return Ok(usage());
            };
            let selected: Option<std::collections::BTreeSet<_>> =
                ordinals.iter().map(positive_number).collect();
            let Some(selected) = selected.filter(|selected| selected.len() == ordinals.len())
            else {
                return Ok(usage());
            };
            write_json(&open()?.attach_zip_members(occurrence, key, &selected)?)?;
        }
        (Some(action @ ("records" | "exceptions")), [revision, cursors @ ..]) if cursors.len() <= 1 => {
            let Some(revision) = positive_number(revision) else {
                return Ok(usage());
            };
            let cursor = cursors.first().and_then(|cursor| cursor.to_str());
            if !cursors.is_empty() && cursor.is_none() {
                return Ok(usage());
            }
            let workspace = open()?;
            let service = Service::open(&workspace)?;
            let page = if action == "exceptions" {
                service.exceptions(revision, cursor, 64)?
            } else {
                service.records(revision, cursor, 64)?
            };
            write_json(&page)?;
        }
        (Some("inventory"), [occurrence]) => {
            let Some(occurrence) = positive_number(occurrence) else {
                return Ok(usage());
            };
            write_json(&doxray::readers::inventory(
                &open()?,
                occurrence,
                0,
                32,
                None,
            )?)?;
        }
        (Some("export"), [revision, artifact]) => {
            let (Some(revision), Some(name)) = (positive_number(revision), artifact.to_str())
            else {
                return Ok(usage());
            };
            let workspace = open()?;
            let mut artifact = Service::open(&workspace)?.artifact(revision, name, None)?;
            let mut stdout = io::stdout().lock();
            io::copy(&mut artifact, &mut stdout)?;
            stdout.flush()?;
        }
        #[cfg(feature = "providers")]
        (Some("redact"), [key, revision, request]) => {
            let (Some(key), Some(revision)) = (key.to_str(), positive_number(revision)) else {
                return Ok(usage());
            };
            let request: doxray::redaction::Request = read_extraction_request(Path::new(request))?;
            if request.extraction_revision != revision {
                return Err("redaction revision differs from the request file".into());
            }
            write_json(&open()?.redact(key, request)?)?;
        }
        #[cfg(feature = "providers")]
        (Some("redacted-export"), [key, id, artifact @ ..]) if artifact.len() <= 1 => {
            let (Some(key), Some(id)) = (key.to_str(), id.to_str()) else {
                return Ok(usage());
            };
            let name = match artifact.first().and_then(|value| value.to_str()) {
                None | Some("report") => "records.json",
                Some("evidence") => "evidence.json",
                Some(name) => name,
            };
            let mut report = open()?.redacted_artifact(key, id, name)?;
            let mut stdout = io::stdout().lock();
            io::copy(&mut report, &mut stdout)?;
            stdout.flush()?;
        }
        (Some("extract-export"), [key, artifact]) => {
            let (Some(key), Some(name)) = (key.to_str(), artifact.to_str()) else {
                return Ok(usage());
            };
            let mut artifact = doxray::extraction::artifact(&open()?, key, name)?;
            let mut stdout = io::stdout().lock();
            io::copy(&mut artifact, &mut stdout)?;
            stdout.flush()?;
        }
        #[cfg(feature = "providers")]
        (Some("extraction-field"), [key, revision, occurrence, record, field]) => {
            let (Some(key), Some(revision), Some(occurrence), Some(record), Some(field)) = (
                key.to_str(), positive_number(revision), positive_number(occurrence),
                record.to_str().and_then(|value| value.parse().ok()), field.to_str(),
            ) else {
                return Ok(usage());
            };
            write_json(&doxray::extraction::field_at(
                &open()?, key, revision, occurrence, record, field,
            )?)?;
        }
        #[cfg(feature = "providers")]
        (Some("job-work"), [key]) => {
            let Some(key) = key.to_str() else {
                return Ok(usage());
            };
            let workspace = open()?;
            write_json(&doxray::extraction_jobs::Job::open(&workspace, key)?.work()?)?;
        }
        #[cfg(feature = "providers")]
        (Some("job-pending"), []) => {
            let workspace = open()?;
            write_json(&doxray::extraction_jobs::pending(&workspace)?)?;
        }
        #[cfg(feature = "providers")]
        (Some("retire-exports"), [key]) => {
            let Some(key) = key.to_str() else {
                return Ok(usage());
            };
            doxray::extraction::retire_exports(&open()?, key)?;
            write_json(&serde_json::json!({"retired": true}))?;
        }
        #[cfg(feature = "providers")]
        (Some("plan-extraction"), [key, request]) => {
            let Some(key) = key.to_str() else {
                return Ok(usage());
            };
            let workspace = open()?;
            let selection = read_extraction_request(Path::new(request))?;
            write_json(&Service::open(&workspace)?.plan_extraction(key, selection)?)?;
        }
        #[cfg(feature = "providers")]
        (Some("extract"), [key, request]) => {
            let Some(key) = key.to_str() else {
                return Ok(usage());
            };
            let workspace = open()?;
            let request = read_extraction_request(Path::new(request))?;
            write_json(&Service::open(&workspace)?.extract(key, request)?)?;
        }
        (Some("publish"), []) => {
            let workspace = open()?;
            if let Some(preset) = preset {
                workspace.seal_with(Some(preset))?;
            }
            print_publication(&workspace, &workspace.publish()?)?;
        }
        (Some(command @ ("report" | "evidence")), [revision]) => {
            let Some(revision) = positive_number(revision) else {
                return Ok(usage());
            };
            let workspace = open()?;
            if command == "report" {
                write_json(&workspace.report(revision)?)?;
            } else {
                write_json(&workspace.evidence(revision)?)?;
            }
        }
        (Some("evidence-blocks"), [revision, occurrence, args @ ..]) if args.len() <= 1 => {
            let (Some(revision), Some(occurrence)) =
                (positive_number(revision), positive_number(occurrence))
            else {
                return Ok(usage());
            };
            let start = match args.first() {
                None => 0,
                Some(start) => match start.to_str().and_then(|start| start.parse().ok()) {
                    Some(start) => start,
                    None => return Ok(usage()),
                },
            };
            write_json(
                &Service::open(&open()?)?.evidence_blocks(revision, occurrence, start, 32)?,
            )?;
        }
        (Some("revise"), [expected, key, reason, replacements @ ..])
            if !replacements.is_empty() && replacements.len() % 2 == 0 =>
        {
            let (Some(expected), Some(key), Some(reason)) =
                (positive_number(expected), key.to_str(), reason.to_str())
            else {
                return Ok(usage());
            };
            let replacements: Option<Vec<_>> = replacements
                .chunks_exact(2)
                .map(|pair| {
                    Some((
                        positive_number(&pair[0])?,
                        Path::new(&pair[1]).to_path_buf(),
                    ))
                })
                .collect();
            let Some(replacements) = replacements else {
                return Ok(usage());
            };
            let workspace = open()?;
            print_publication(
                &workspace,
                &workspace.revise(expected, key, reason, &replacements)?,
            )?;
        }
        _ => return Ok(usage()),
    }
    Ok(ExitCode::SUCCESS)
}

fn admit(
    workspace: &Workspace,
    key: &str,
    role: SourceRole,
    file: &Path,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let receipt = workspace.admit(key, role, file)?;
    write_json(&receipt)?;
    Ok(if receipt.rejected.is_some() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn select_workflow(preset: Option<Workflow>, args: &[OsString]) -> Option<Option<Workflow>> {
    match args {
        [] => Some(preset),
        [value] => {
            let value = value.to_str()?;
            let workflow = match value {
                "document-analysis" | "document_analysis" => Workflow::DocumentAnalysis,
                "invoice-po" | "invoice_po" => Workflow::InvoicePo,
                _ => Workflow::from_id(value)?,
            };
            preset
                .is_none_or(|preset| preset == workflow)
                .then_some(Some(workflow))
        }
        _ => None,
    }
}

fn positive_number(value: &OsString) -> Option<u64> {
    value
        .to_str()?
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0)
}

fn print_publication(
    workspace: &Workspace,
    publication: &Publication,
) -> Result<(), Box<dyn std::error::Error>> {
    write_json(&serde_json::json!({
        "bundle": workspace.bundle(publication.revision).display().to_string(),
        "publication": publication,
    }))
}

fn write_json(value: &impl Serialize) -> Result<(), Box<dyn std::error::Error>> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, value)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}

fn read_extraction_request<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<T, Box<dyn std::error::Error>> {
    use std::io::Read;
    const LIMIT: u64 = 256 << 10;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err("JSON request exceeds 256 KiB".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}
