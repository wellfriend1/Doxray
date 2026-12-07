// In-memory stand-in for `@/backend/repositories/storage/context` used by
// canonical-object-oracle.mjs (the Prisma client is not needed to compare the
// canonical object store's behaviour).

export function storageDatabaseContext() {
  return { db: globalThis.__canonicalObjectOracleDb };
}

export async function runStorageTransaction(operation) {
  return operation({ db: globalThis.__canonicalObjectOracleDb });
}
