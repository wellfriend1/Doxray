/**
 * QF-5084, QF-5400: a request whose upload reports its bytes. `fetch` cannot
 * report the bytes it has sent, so a body with a progress listener goes
 * through XMLHttpRequest, and the answer is returned as a `Response`, read
 * exactly as a `fetch` answer is. The signal aborts the upload (an
 * `AbortError`, as `fetch` rejects); a dropped connection is a `TypeError`.
 */
export type UploadProgressListener = (sent: number, total: number) => void;

export function sendWithUploadProgress(
  method: string,
  url: string,
  init: { headers?: Record<string, string>; body: XMLHttpRequestBodyInit; signal?: AbortSignal; withCredentials?: boolean; onUploadProgress: UploadProgressListener },
): Promise<Response> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open(method, url);
    xhr.withCredentials = init.withCredentials ?? false;
    for (const [name, value] of Object.entries(init.headers ?? {})) xhr.setRequestHeader(name, value);
    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable) init.onUploadProgress(event.loaded, event.total);
    };
    xhr.onload = () => {
      const headers = new Headers();
      for (const line of xhr.getAllResponseHeaders().trim().split(/[\r\n]+/)) {
        const at = line.indexOf(":");
        if (at > 0) headers.append(line.slice(0, at).trim(), line.slice(at + 1).trim());
      }
      const status = xhr.status >= 200 && xhr.status <= 599 ? xhr.status : 502;
      const empty = status === 204 || status === 205 || status === 304;
      resolve(new Response(empty ? null : xhr.responseText, { status, headers }));
    };
    xhr.onerror = () => reject(new TypeError("Failed to fetch"));
    xhr.onabort = () => reject(new DOMException("The operation was aborted.", "AbortError"));
    if (init.signal) {
      if (init.signal.aborted) {
        reject(new DOMException("The operation was aborted.", "AbortError"));
        return;
      }
      init.signal.addEventListener("abort", () => xhr.abort(), { once: true });
    }
    xhr.send(init.body);
  });
}
