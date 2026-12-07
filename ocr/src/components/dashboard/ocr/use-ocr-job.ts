"use client";

import * as React from "react";

import { cancelOcrJob, deleteOcrJob, getOcrJob, ocrIdempotencyKey, type OcrJob } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrJobFinished } from "@/lib/ocr/formats";
import { pageGateDestination } from "@/lib/page-data/client";

type JobState = { status: "loading" } | { status: "ready"; job: OcrJob } | { status: "error"; error: unknown };

/** Poll every 2 seconds for the first minute, then every 5; stop once the job has finished and its result is not still being assembled. */
function nextPoll(startedAt: number) {
  return Date.now() - startedAt > 60_000 ? 5_000 : 2_000;
}

/**
 * One job, polled with `GET /jobs/{id}` until it finishes (and, for a
 * cancelled job, until the result of its read pages is ready), plus its two
 * writes: `POST /jobs/{id}/cancel` (stop a running job; pages already read
 * stay charged and keep their results) and `DELETE /jobs/{id}` (delete a
 * job's files and results now). A failed poll keeps the last known job on
 * screen and tries again; an ended session goes to sign-in as every
 * dashboard read does.
 */
export function useOcrJob(jobId: string) {
  const [state, setState] = React.useState<JobState>({ status: "loading" });
  const [attempt, setAttempt] = React.useState(0);
  const [pollFailed, setPollFailed] = React.useState(false);
  const [removing, setRemoving] = React.useState(false);
  const [removeError, setRemoveError] = React.useState<string | null>(null);
  const removeIntent = React.useRef<string | null>(null);
  const [canceling, setCanceling] = React.useState(false);
  const cancelIntent = React.useRef<string | null>(null);
  const known = React.useRef(false);

  React.useEffect(() => {
    const controller = new AbortController();
    const startedAt = Date.now();
    let timer: number | undefined;
    const tick = async () => {
      try {
        const job = await getOcrJob(jobId, { signal: controller.signal });
        if (controller.signal.aborted) return;
        known.current = true;
        setPollFailed(false);
        setState({ status: "ready", job });
        if (!ocrJobFinished(job.status) || job.result.pending) timer = window.setTimeout(() => void tick(), nextPoll(startedAt));
      } catch (error) {
        if (controller.signal.aborted) return;
        const destination = pageGateDestination(error, `${window.location.pathname}${window.location.search}`);
        if (destination) {
          window.location.replace(destination);
          return;
        }
        if (known.current) {
          setPollFailed(true);
          timer = window.setTimeout(() => void tick(), 10_000);
          return;
        }
        setState({ status: "error", error });
      }
    };
    void tick();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [jobId, attempt]);

  async function cancel() {
    cancelIntent.current ??= ocrIdempotencyKey();
    setCanceling(true);
    setRemoveError(null);
    try {
      const job = await cancelOcrJob(jobId, cancelIntent.current);
      cancelIntent.current = null;
      setState({ status: "ready", job });
      // Keep following the job while the result of its read pages is assembled.
      if (job.result.pending) setAttempt((value) => value + 1);
    } catch (error) {
      setRemoveError(ocrErrorMessage(error));
    } finally {
      setCanceling(false);
    }
  }

  async function remove() {
    removeIntent.current ??= ocrIdempotencyKey();
    setRemoving(true);
    setRemoveError(null);
    try {
      const job = await deleteOcrJob(jobId, removeIntent.current);
      removeIntent.current = null;
      setState({ status: "ready", job });
    } catch (error) {
      setRemoveError(ocrErrorMessage(error));
    } finally {
      setRemoving(false);
    }
  }

  return {
    state,
    retry: () => {
      known.current = false;
      setState({ status: "loading" });
      setAttempt((value) => value + 1);
    },
    pollFailed,
    cancel,
    canceling,
    remove,
    removing,
    removeError,
  };
}

export type OcrJobController = ReturnType<typeof useOcrJob>;
