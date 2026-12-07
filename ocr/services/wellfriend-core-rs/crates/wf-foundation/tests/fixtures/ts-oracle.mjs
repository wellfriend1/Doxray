// Test-only TypeScript oracle for the wf-foundation storage/envelope ports.
// Run from the repository root:
//   node --import ./scripts/lib/register-tsx-alias.mjs --import tsx \
//     services/wellfriend-core-rs/crates/wf-foundation/tests/fixtures/ts-oracle.mjs <mode>
// Reads one JSON request on stdin and writes one JSON result on stdout.

import path from "node:path";
import process from "node:process";
import { pathToFileURL } from "node:url";

const root = process.cwd();
const load = (relative) => import(pathToFileURL(path.join(root, relative)).href);

async function readInput() {
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}");
}

async function keyService(input) {
  if (input.socketPath) {
    const { RootControlledEnvelopeKeyService } = await load(
      "src/backend/integrations/storage/root-controlled-envelope-key-service.ts",
    );
    return new RootControlledEnvelopeKeyService({ socketPath: input.socketPath, timeoutMs: 5_000 });
  }
  const { TestEnvelopeKeyService } = await load("src/backend/integrations/storage/envelope-encryption.ts");
  return new TestEnvelopeKeyService(Buffer.from(input.rootKeyBase64, "base64"), {
    allowUnsafeTestFixture: true,
  });
}

async function vps(input) {
  const { VpsLocalObjectStorage } = await load("src/backend/integrations/storage/vps-local.ts");
  return new VpsLocalObjectStorage({
    provider: "vps_local",
    required: true,
    localRoot: input.root,
    prefix: input.prefix,
  });
}

function metadataJson(metadata) {
  return {
    key: metadata.key,
    size: metadata.size,
    contentType: metadata.contentType,
    etag: metadata.etag,
    sha256: metadata.sha256,
  };
}

const modes = {
  async encrypt(input) {
    const { encryptObjectBytes } = await load("src/backend/integrations/storage/envelope-encryption.ts");
    const encrypted = await encryptObjectBytes({
      bytes: Buffer.from(input.plaintextBase64, "base64"),
      sensitive: true,
      context: input.context,
      keyService: await keyService(input),
    });
    return {
      plaintextSha256: encrypted.plaintextSha256,
      ciphertextSha256: encrypted.ciphertextSha256,
      storedBytesBase64: Buffer.from(encrypted.storedBytes).toString("base64"),
      encryptionMode: encrypted.encryptionMode,
      metadataJson: JSON.stringify(encrypted.metadata),
      wrappedKeyBase64: encrypted.wrappedKeyBase64,
    };
  },
  async decrypt(input) {
    const { decryptObjectBytes } = await load("src/backend/integrations/storage/envelope-encryption.ts");
    const plaintext = await decryptObjectBytes({
      storedBytes: Buffer.from(input.storedBytesBase64, "base64"),
      expectedPlaintextSha256: input.expectedPlaintextSha256,
      metadata: JSON.parse(input.metadataJson),
      wrappedKeyBase64: input.wrappedKeyBase64,
      context: input.context,
      keyService: await keyService(input),
    });
    return { plaintextBase64: Buffer.from(plaintext).toString("base64") };
  },
  async presign(input) {
    const { S3Client, GetObjectCommand, PutObjectCommand } = await import("@aws-sdk/client-s3");
    const { getSignedUrl } = await import("@aws-sdk/s3-request-presigner");
    const client = new S3Client({
      endpoint: input.endpoint,
      region: input.region,
      forcePathStyle: true,
      credentials: { accessKeyId: input.accessKeyId, secretAccessKey: input.secretAccessKey },
    });
    const command = input.operation === "put"
      ? new PutObjectCommand({
        Bucket: input.bucket,
        Key: input.key,
        ContentType: input.contentType,
        ChecksumSHA256: input.sha256Base64,
      })
      : new GetObjectCommand({ Bucket: input.bucket, Key: input.key });
    return {
      url: await getSignedUrl(client, command, {
        expiresIn: input.expiresIn,
        signingDate: new Date(input.signingDate),
      }),
    };
  },
  async config(input) {
    const { readObjectStorageConfig } = await load("src/backend/integrations/storage/config.ts");
    return {
      results: input.cases.map((env) => {
        try {
          const config = readObjectStorageConfig(env);
          return {
            provider: config.provider,
            required: config.required,
            localRoot: config.localRoot,
            endpoint: config.endpoint,
            region: config.region,
            bucket: config.bucket,
            prefix: config.prefix,
            presignTtlSeconds: config.presignTtlSeconds,
          };
        } catch (error) {
          return { error: error instanceof Error ? error.message : String(error) };
        }
      }),
    };
  },
  async "envelope-config"(input) {
    const { createEnvelopeKeyService } = await load(
      "src/backend/integrations/storage/envelope-key-service-config.ts",
    );
    return {
      results: input.cases.map((env) => {
        try {
          return { provider: createEnvelopeKeyService(env).provider };
        } catch (error) {
          return { error: error instanceof Error ? error.message : String(error) };
        }
      }),
    };
  },
  async "s3-ops"(input) {
    const { S3CompatibleObjectStorage } = await load("src/backend/integrations/storage/bunny-s3.ts");
    const storage = new S3CompatibleObjectStorage({
      provider: "s3_compatible",
      required: false,
      localRoot: "./var/object-storage",
      endpoint: input.endpoint,
      region: "us-east-1",
      bucket: "bucket",
      accessKeyId: "writer",
      secretAccessKey: "write-secret",
      readOnlyAccessKeyId: "reader",
      readOnlySecretAccessKey: "read-secret",
      credentialRevision: "rev",
      prefix: "wellfriend",
      presignTtlSeconds: 120,
    });
    const log = [];
    const record = async (label, run) => {
      try {
        const value = await run();
        log.push({ label, ok: true, value: value === undefined ? null : JSON.parse(JSON.stringify(value)) });
      } catch (error) {
        log.push({ label, ok: false, error: error?.name ?? String(error) });
      }
    };
    await record("put", () => storage.putObject({
      key: "docs/a b.pdf",
      body: Buffer.from("%PDF"),
      contentType: "application/pdf",
      cacheControl: "no-store",
    }));
    await record("get", async () => {
      const object = await storage.getObject("docs/a b.pdf");
      return { ...object, body: Buffer.from(object.body).toString("base64") };
    });
    await record("head-missing", () => storage.headObject("docs/missing"));
    await record("copy", () => storage.copyObject("docs/a b.pdf", "docs/c.pdf"));
    await record("list", () => storage.listObjects({ prefix: "docs", limit: 3 }));
    const upload = await storage.createMultipartUpload({ key: "big.bin", contentType: "application/zip", cacheControl: "private" });
    const two = await storage.uploadPart({ ...upload, partNumber: 2, body: Buffer.from("world") });
    const one = await storage.uploadPart({ ...upload, partNumber: 1, body: Buffer.from("hello ") });
    await record("complete", () => storage.completeMultipartUpload({ ...upload, parts: [two, one] }));
    const gone = await storage.createMultipartUpload({ key: "gone.bin", contentType: "text/plain" });
    await record("abort", () => storage.abortMultipartUpload(gone));
    await record("delete", () => storage.deleteObject("docs/c.pdf"));
    return { log };
  },
  async collate(input) {
    return { sorted: [...input.names].sort((left, right) => left.localeCompare(right)) };
  },
  async "vps-put"(input) {
    const storage = await vps(input);
    return metadataJson(await storage.putObject({
      key: input.key,
      body: Buffer.from(input.bodyBase64, "base64"),
      contentType: input.contentType,
      cacheControl: input.cacheControl ?? undefined,
    }));
  },
  async "vps-get"(input) {
    const storage = await vps(input);
    try {
      const object = await storage.getObject(input.key);
      return { ...metadataJson(object), bodyBase64: Buffer.from(object.body).toString("base64") };
    } catch (error) {
      return { error: error instanceof Error ? error.message : String(error) };
    }
  },
  async "vps-list"(input) {
    const storage = await vps(input);
    const inventory = await storage.listObjects({ prefix: input.prefix_filter, limit: input.limit });
    return { keys: inventory.objects.map((object) => object.key), truncated: inventory.truncated };
  },
};

const mode = process.argv[2];
if (!modes[mode]) {
  process.stderr.write(`unknown mode ${mode}\n`);
  process.exit(2);
}
const output = await modes[mode](await readInput());
process.stdout.write(`${JSON.stringify(output)}\n`);
