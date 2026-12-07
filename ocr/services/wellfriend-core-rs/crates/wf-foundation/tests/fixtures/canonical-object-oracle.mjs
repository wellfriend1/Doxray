// Test-only TypeScript oracle for `wf_foundation::canonical_object`.
// Runs the real `writeCanonicalStorageObject` / `readCanonicalStorageObject`
// (src/backend/application/storage/canonical-object.ts) with the real
// envelope encryption, `TestEnvelopeKeyService` and `VpsLocalObjectStorage`.
// Only the Prisma context (`@/backend/repositories/storage/context`) is
// replaced, by an in-memory table the request seeds and the response returns,
// so the Rust test can move rows between the two implementations through
// PostgreSQL. Run from the repository root:
//   node --import ./scripts/lib/register-tsx-alias.mjs --import tsx \
//     services/wellfriend-core-rs/crates/wf-foundation/tests/fixtures/canonical-object-oracle.mjs <mode>
// Reads one JSON request on stdin and writes one JSON result on stdout.

import { randomBytes } from "node:crypto";
import module from "node:module";
import path from "node:path";
import process from "node:process";
import { pathToFileURL } from "node:url";

const contextStub = new URL("./canonical-object-context-stub.mjs", import.meta.url).href;
const root = process.cwd();
// A synchronous hook (QF-2046): the alias loader and tsx resolve `@/` paths in
// synchronous hooks that run before any `register()` hook, so an async hook
// never saw the specifier and the real Prisma store wrote to DATABASE_URL.
// The stub replaces the module by its alias and by its resolved file.
const contextUrl = pathToFileURL(path.join(root, "src/backend/repositories/storage/context.ts")).href;
module.registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "@/backend/repositories/storage/context") {
      return { url: contextStub, format: "module", shortCircuit: true };
    }
    const resolved = next(specifier, context);
    return resolved.url === contextUrl ? { url: contextStub, format: "module", shortCircuit: true } : resolved;
  },
});
const load = (relative) => import(pathToFileURL(path.join(root, relative)).href);

async function readInput() {
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}");
}

function memoryDatabase(rows) {
  const objects = rows.map((row) => ({ ...row }));
  const audits = [];
  const outbox = [];
  const dualWrites = [];
  const matches = (row, where) =>
    Object.entries(where).every(([key, value]) => row[key] === value);
  return {
    objects,
    audits,
    outbox,
    dualWrites,
    storageObject: {
      async findUnique({ where }) {
        const key = where.organisationId_workspaceId_resourceType_resourceId_logicalPurpose;
        return objects.find((row) => matches(row, key)) ?? null;
      },
      async findFirst({ where }) {
        const { OR, ...rest } = where;
        return objects.find((row) =>
          OR.some((alternative) => matches(row, alternative)) && matches(row, rest)) ?? null;
      },
      async create({ data }) {
        const row = {
          id: `ts${randomBytes(10).toString("hex")}`,
          providerEtag: null,
          storageStatus: "pending",
          verificationStatus: "pending",
          legalHoldState: "none",
          deletionState: "ACTIVE",
          purgeAttempts: 0,
          lastPurgeErrorCode: null,
          ...data,
        };
        objects.push(row);
        return { ...row };
      },
      async update({ where, data }) {
        const row = objects.find((candidate) => candidate.id === where.id);
        Object.assign(row, data);
        return { ...row };
      },
    },
    storageObjectAuditEvent: {
      async create({ data }) {
        audits.push(data);
        return data;
      },
    },
    domainEventOutbox: {
      async upsert({ where, create }) {
        if (!outbox.some((event) => event.idempotencyKey === where.idempotencyKey)) outbox.push(create);
        return create;
      },
    },
    storageDualWriteAttempt: {
      async create({ data }) {
        dualWrites.push({ status: "pending", ...data });
        return data;
      },
      async updateMany({ where, data }) {
        for (const attempt of dualWrites) {
          if (matches(attempt, where)) Object.assign(attempt, data);
        }
      },
    },
  };
}

function plain(value) {
  return JSON.parse(JSON.stringify(value, (_, entry) => (typeof entry === "bigint" ? entry.toString() : entry)));
}

async function dependencies(input) {
  const { VpsLocalObjectStorage } = await load("src/backend/integrations/storage/vps-local.ts");
  const { TestEnvelopeKeyService } = await load("src/backend/integrations/storage/envelope-encryption.ts");
  const config = {
    provider: "vps_local",
    required: true,
    localRoot: input.root,
    prefix: input.prefix,
    region: "vps-local",
    bucket: "vps-local",
  };
  return {
    config,
    storage: new VpsLocalObjectStorage(config),
    keyService: new TestEnvelopeKeyService(Buffer.from(input.rootKeyBase64, "base64"), {
      allowUnsafeTestFixture: true,
    }),
    canonical: await load("src/backend/application/storage/canonical-object.ts"),
  };
}

const modes = {
  async write(input) {
    const db = memoryDatabase(input.rows ?? []);
    globalThis.__canonicalObjectOracleDb = db;
    const { config, storage, keyService, canonical } = await dependencies(input);
    try {
      const record = await canonical.writeCanonicalStorageObject({
        operation: input.operation,
        storage,
        config,
        keyService,
        namespace: input.namespace,
        bytes: Buffer.from(input.bytesBase64, "base64"),
        mimeType: input.mimeType,
        sensitive: input.sensitive,
        logicalPurpose: input.logicalPurpose,
        resourceType: input.resourceType,
        resourceId: input.resourceId,
        retentionProfile: input.retentionProfile,
        localResource: input.localResource ?? undefined,
      });
      return plain({ record, objects: db.objects, audits: db.audits, outbox: db.outbox, dualWrites: db.dualWrites });
    } catch (error) {
      return plain({ error: error instanceof Error ? error.message : String(error), objects: db.objects });
    }
  },
  async read(input) {
    globalThis.__canonicalObjectOracleDb = memoryDatabase(input.rows ?? []);
    const { config, storage, keyService, canonical } = await dependencies(input);
    try {
      const bytes = await canonical.readCanonicalStorageObject({
        operation: input.operation,
        storage,
        config,
        objectId: input.objectId,
        keyService,
      });
      return { plaintextBase64: Buffer.from(bytes).toString("base64") };
    } catch (error) {
      return { error: error instanceof Error ? error.message : String(error) };
    }
  },
};

const mode = process.argv[2];
if (!modes[mode]) {
  process.stderr.write(`unknown mode ${mode}\n`);
  process.exit(2);
}
const output = await modes[mode](await readInput());
process.stdout.write(`${JSON.stringify(output)}\n`);
