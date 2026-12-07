/** The one `process.env` read in the editor (`pdf-engine-client.ts`): the build replaces it with the pinned engine version. */
declare const process: { env: { NEXT_PUBLIC_EDITOR_ENGINE_VERSION?: string } };
