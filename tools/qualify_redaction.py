"""Build a real native extraction and verify its immutable redacted view."""

from pathlib import Path
import sys


sys.argv.append("layout-shuffle")
source = (Path.home() / "doxray-quorum-layout-shuffle.py").read_text()
source = source.replace("def qualify_layout_shuffle(", "def unused_layout_shuffle(", 1)
fixture = '''
def qualify_layout_shuffle(config, policy, catalog):
    batch = root / "batch"
    fixtures = ["105.00 USD", "-10.00 USD"]
    fields = [("name", "Name", "text"), ("department", "Department", "text"),
              ("amount", "Amount", "money")]
    plan = {
        "fields": [{"id": key, "label": label, "kind": kind, "description": label}
                   for key, label, kind in fields],
        "formats": ["json"],
        "recognize": False,
        "workflow": {"nodes": [{"id": "totals", "input": "records",
                               "step": {"op": "aggregate", "group_by": ["department"],
                                        "measures": [{"op": "sum", "field": "amount",
                                                      "column": "sum"}]}}],
                     "output": "totals"},
    }
    for i, value in enumerate(fixtures, 1):
        fixture = root / f"statement-{i}.pdf"
        pdf(fixture, 1, [f"Name: Person{i}", "Department: Production", f"Amount: {value}"])
        workspace = batch / "shards" / f"{i:08}"
        run(binary, "workspace", workspace, "admit", f"statement-{i}", fixture)
        run(binary, "batch", batch, "append", i)
    run(binary, "batch", batch, "seal")
    anchor_request = {"version": 1, "operation": "pdf_anchors", "occurrence": 1, "page": 1,
                      "required_labels": [label.lower() for _, label, _ in fields]}
    anchor_reply = subprocess.run(
        [binary, "service-v1", batch / "shards/00000001"],
        input=json.dumps(anchor_request).encode() + b"\\n", check=True, capture_output=True)
    anchors = json.loads(anchor_reply.stdout)["result"]
    assert len(anchors) == 3, anchors
    catalog.write_text(json.dumps({"with-department": [{
        "version": 1, "state": "approved", "plan": plan,
        "layout": {"anchors": anchors,
                   "labels": {label.lower(): key for key, label, _ in fields}},
    }]}))
    plan_path = root / "plan.json"
    plan_path.write_text(json.dumps(plan))
    command = (binary, "quorum", config)
    run(*command, "initialize", batch)
    scope = json.loads(run(*command, "scope"))
    policy.write_text(json.dumps({
        "enabled": True, "scope": scope, "budget_micro_usd": 1, "requests_per_minute": 10,
        "allowed": {}, "endpoints": {}, "routes": {},
    }))
    run(*command, "authorize", plan_path, 2, 1)
    extracted = {}
    for i, expected in enumerate(fixtures, 1):
        run(*command, "work", i)
        record = json.loads(run(*command, "extract", i))
        extracted[i] = record
        original = run(*command, "export", i, "records.json")
        assert json.loads(original)["sources"][0]["records"][0]["fields"]["amount"]["value"] == expected
    usage = json.loads(run(*command, "usage"))
    assert not any(usage.values()), usage

    def view(partition, request, env=None):
        record = extracted[partition]
        workspace = (mounts[0] / "smoke" / "extracted" / f"{partition:08}" / record["attempt"]
                     / f"partition-{partition:08}" / "snapshot" / "workspace")
        request_path = root / f"redact-{partition}.json"
        request_path.write_text(json.dumps(request))
        manifest = json.loads(run(binary, "workspace", workspace, "redact",
                                  "quorum-extraction-v1", 1, request_path))
        redacted = run(binary, "workspace", workspace, "redacted-export",
                       "quorum-extraction-v1", manifest["id"])
        import hashlib
        assert hashlib.sha256(redacted).hexdigest() == manifest["report"]["sha256"]
        return workspace, manifest, json.loads(redacted)

    workspace, manifest, report = view(1, {"extraction_revision": 1, "fields": ["amount"],
                                              "formats": ["html", "csv", "docx"]})
    assert manifest["masked_records"] == 1 and manifest["masked_fields"] == 1, manifest
    assert manifest["omitted_derived"] == ["workflow_result"], manifest
    assert manifest["masked_blocks"] == 1 and manifest["evidence"], manifest
    masked_evidence = run(binary, "workspace", workspace, "redacted-export",
                          "quorum-extraction-v1", manifest["id"], "evidence")
    import hashlib as _hashlib
    assert _hashlib.sha256(masked_evidence).hexdigest() == manifest["evidence"]["sha256"]
    blocks = json.loads(masked_evidence)
    assert sum(1 for block in blocks if block["text"] == "[redacted]") == 1, blocks
    assert any("Person1" in block["text"] for block in blocks), blocks
    assert manifest["formats"] == ["records.csv", "records.docx", "records.html"], manifest
    rendered = {}
    for name in manifest["formats"]:
        data = run(binary, "workspace", workspace, "redacted-export",
                   "quorum-extraction-v1", manifest["id"], name)
        artifact = next(row for row in manifest["rendered"] if row["name"] == name)
        assert _hashlib.sha256(data).hexdigest() == artifact["sha256"], name
        rendered[name] = data
    for name in ("records.csv", "records.html"):
        assert b"[redacted]" in rendered[name] and b"105.00" not in rendered[name], name
    assert rendered["records.docx"][:2] == b"PK", "docx is not an OOXML package"
    record = report["sources"][0]["records"][0]
    assert record["fields"]["amount"] == {"value": "[redacted]", "evidence": {"kind": "redacted"}}, record
    assert record["fields"]["name"]["value"] == "Person1"
    assert "amount" not in record.get("accepted", [])
    assert report.get("workflow_result") is None, report

    # The original export is untouched and the same request replays.
    original = run(*command, "export", 1, "records.json")
    assert json.loads(original)["sources"][0]["records"][0]["fields"]["amount"]["value"] == "105.00 USD"
    request_path = root / "redact-1.json"
    replayed = json.loads(run(binary, "workspace", workspace, "redact",
                              "quorum-extraction-v1", 1, request_path))
    assert replayed == manifest

    # A subset request masks only the selected occurrence.
    _, subset, subset_report = view(2, {"extraction_revision": 1, "fields": ["amount"],
                                        "occurrences": [1]})
    assert subset["masked_fields"] == 1, subset
    assert subset["id"] != manifest["id"]
    assert subset_report["sources"][0]["records"][0]["fields"]["amount"]["value"] == "[redacted]"

    # Unknown field and empty selection are refused.
    for bad in ({"extraction_revision": 1, "fields": ["missing"]},
                {"extraction_revision": 1, "fields": []},
                {"extraction_revision": 2, "fields": ["amount"]}):
        path = root / "bad.json"
        path.write_text(json.dumps(bad))
        refused = subprocess.run(
            list(map(str, [binary, "workspace", workspace, "redact",
                           "quorum-extraction-v1", 1, path])),
            capture_output=True, timeout=30,
        )
        assert refused.returncode != 0, (bad, refused.stdout, refused.stderr)

    result = {
        "masked_fields": manifest["masked_fields"],
        "masked_records": manifest["masked_records"],
        "omitted_derived": manifest["omitted_derived"],
        "subset_masked": subset["masked_fields"],
        "original_untouched": True,
        "idempotent": True,
        "refusals": 3,
    }
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\\n")
    log("redaction_view_verified", **result)
'''
exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-redaction", "exec"))
