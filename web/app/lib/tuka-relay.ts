// The browser must never send a v2 credential through fetch, a URL or the BFF.
let worker: Worker | undefined;

export async function relayFetch(base: string, url: string, init: RequestInit): Promise<Response> {
  const endpoint = new URL(base);
  const pin = /^\/i\/([a-f0-9]{64})$/.exec(endpoint.pathname)?.[1];
  const request = new Request(url, init);
  if (!pin || base !== `https://${endpoint.host}/i/${pin}` || !url.startsWith(base + "/") ||
      !request.headers.get("Authorization")?.startsWith(`Bearer t2.${pin}.`)) {
    throw new Error("加密中继地址与设备身份不匹配，请重新配对");
  }

  // Request supplies the same multipart boundary to both body and headers.
  const body = new Uint8Array(await request.arrayBuffer());
  if (body.length > 64 << 20) throw new Error("请求超过 64 MiB");
  const signal = init.signal;
  signal?.throwIfAborted();
  const runtime = worker ??= new Worker("/tuka-relay-worker.js");
  const { port1: port, port2 } = new MessageChannel();
  return new Promise((resolve, reject) => {
    let stream: ReadableStreamDefaultController<Uint8Array> | undefined;
    let resume: (() => void) | undefined;
    function cleanup() {
      signal?.removeEventListener("abort", abort);
      runtime.removeEventListener("error", failed);
      port.close();
      resume?.();
    }
    function fail(error: unknown) {
      stream?.error(error);
      reject(error);
      cleanup();
    }
    function failed() {
      worker = undefined;
      fail(new Error("无法启动加密中继模块"));
    }
    function abort() {
      port.postMessage("cancel");
      fail(signal?.reason ?? new DOMException("Aborted", "AbortError"));
    }
    signal?.addEventListener("abort", abort, { once: true });
    runtime.addEventListener("error", failed);
    port.onmessage = ({ data }) => {
      if (data.error) return fail(new Error(data.error));
      if (data.status) {
        const empty = request.method === "HEAD" || [204, 205, 304].includes(data.status);
        const responseBody = empty ? null : new ReadableStream<Uint8Array>({
          start(controller) { stream = controller; },
          pull() {
            return new Promise<void>((done) => {
              resume = done;
              port.postMessage("read");
            });
          },
          cancel() {
            port.postMessage("cancel");
            cleanup();
          },
        });
        resolve(new Response(responseBody, { status: data.status, headers: data.headers }));
        if (empty) { port.postMessage("cancel"); cleanup(); }
      } else if (data.chunk) {
        stream?.enqueue(data.chunk);
        resume?.();
      } else if (data.done) {
        stream?.close();
        cleanup();
      }
    };
    runtime.postMessage({
      base, path: url.slice(base.length), method: request.method, body,
      headers: JSON.stringify(Object.fromEntries(request.headers)),
    }, [body.buffer, port2]);
  });
}
