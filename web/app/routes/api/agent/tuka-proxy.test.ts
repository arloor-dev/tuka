import assert from "node:assert/strict";
import dns from "node:dns";
import { afterEach, describe, it } from "node:test";
import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import { action, loader } from "~/routes/api/agent/tuka-proxy";

const originalFetch = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = originalFetch;
});

function makeLoaderArgs(request: Request, splat: string): LoaderFunctionArgs {
  return {
    request,
    url: new URL(request.url),
    pattern: "/api/agent/tuka/*",
    params: { "*": splat },
    context: {},
  };
}

function makeActionArgs(request: Request, splat: string): ActionFunctionArgs {
  return {
    request,
    url: new URL(request.url),
    pattern: "/api/agent/tuka/*",
    params: { "*": splat },
    context: {},
  };
}

describe("tuka-proxy target routing", () => {
  it("keeps MCP administration local to the desktop", async () => {
    for (const [method, path] of [["GET", "mcp/servers"], ["POST", "mcp/servers/import"], ["POST", "mcp/servers/docs/enable"]]) {
      const req = new Request("https://example.com/api/agent/tuka/" + path, { method });
      const response = method === "GET"
        ? await loader(makeLoaderArgs(req, path))
        : await action(makeActionArgs(req, path));
      assert.equal(response.status, 400);
      assert.match(await response.text(), /不支持的 Tuka 接口/);
    }
  });

  it("rejects requests without an explicit target URL", async () => {
    let fetchCalled = false;
    globalThis.fetch = (async () => {
      fetchCalled = true;
      return new Response("unexpected", { status: 500 });
    }) as typeof fetch;

    const req = new Request("https://tuka.arloor.com/api/agent/tuka/memories", {
      method: "GET",
    });
    const resp = await loader(makeLoaderArgs(req, "memories"));
    assert.equal(resp.status, 400);
    assert.equal(fetchCalled, false);
  });

  it("does not forward X-Tuka-User-ID when proxying a custom Tuka target", async () => {
    const calls: Array<{ url: string; headers: Headers }> = [];
    globalThis.fetch = (async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      calls.push({ url, headers: new Headers(init?.headers) });
      return new Response(JSON.stringify({ index: "MEMORY.md", notes: [] }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }) as typeof fetch;

    const req = new Request("https://tuka.arloor.com/api/agent/tuka/memories", {
      method: "GET",
      headers: {
        Cookie: "website=ignored",
        "X-Tuka-Target-URL": "https://93.184.216.34:18789",
        "X-Tuka-Target-Token": "custom-target-token",
        "X-Tuka-User-ID": "spoofed@example.com",
      },
    });
    const resp = await loader(makeLoaderArgs(req, "memories"));
    assert.equal(resp.status, 200);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "https://93.184.216.34:18789/api/chat/memories");
    assert.equal(calls[0].headers.get("Authorization"), "Bearer custom-target-token");
    assert.equal(calls[0].headers.get("X-Tuka-User-ID"), null);
    assert.equal(calls[0].headers.get("Cookie"), null);
  });

  it("forwards anonymous requests with instance credentials and preserves target 401", async () => {
    let forwarded = false;
    globalThis.fetch = async (_, init) => {
      forwarded = true;
      assert.equal(new Headers(init?.headers).get("Authorization"), "Bearer instance-token");
      assert.equal(init?.redirect, "manual");
      assert.ok(init && "dispatcher" in init);
      return Response.json({ error: "invalid instance token" }, { status: 401 });
    };
    const req = new Request("https://web.example.com/api/agent/tuka/capabilities", {
      headers: { "X-Tuka-Target-URL": "https://93.184.216.34", "X-Tuka-Target-Token": "instance-token" },
    });
    const resp = await loader(makeLoaderArgs(req, "capabilities"));
    assert.equal(forwarded, true);
    assert.equal(resp.status, 401);
    assert.deepEqual(await resp.json(), { error: "invalid instance token" });
  });

  it("rejects unsafe destinations, missing credentials and unsupported routes before forwarding", async () => {
    let calls = 0;
    globalThis.fetch = async () => { calls++; return new Response(); };
    const check = async (url: string, path = "sessions", method = "GET", token = "instance-token") => {
      const req = new Request(`https://web.example.com/api/agent/tuka/${path}`, {
        method, headers: { "X-Tuka-Target-URL": url, "X-Tuka-Target-Token": token },
      });
      const response = await action(makeActionArgs(req, path));
      assert.equal(response.status, token ? 400 : 401);
    };
    for (const url of ["http://localhost", "http://127.0.0.1", "http://[::1]", "http://[::ffff:127.0.0.1]",
      "https://10.1.1.2", "http://169.254.169.254", "https://server.internal", "file:///tmp", "https://example.org/?q=1"]) {
      await check(url);
    }
    const base = "https://93.184.216.34";
    await check(base, "sessions", "GET", "");
    await check(base, "sessions", "GET", "t2.invalid");
    await check(base, "sessions/%2e%2e");
    await check(base, "sessions/..");
    await check(base, "instance/restart", "POST");
    await check(base, "models", "DELETE");
    assert.equal(calls, 0);
  });

  it("checks DNS answers at socket creation and rejects mixed public/private records", async (t) => {
    const resolve = t.mock.method(dns, "lookup", (_host: string, _options: unknown, done: (err: null, answers: dns.LookupAddress[]) => void) => {
      queueMicrotask(() => done(null, [
        { address: "127.0.0.1", family: 4 },
        { address: "93.184.216.34", family: 4 },
      ]));
    });
    const req = new Request("https://web.example.com/api/agent/tuka/models", {
      headers: { "X-Tuka-Target-URL": "https://fixture.invalid", "X-Tuka-Target-Token": "instance-token" },
    });
    const response = await loader(makeLoaderArgs(req, "models"));
    assert.equal(response.status, 502);
    assert.equal(resolve.mock.callCount(), 1);
  });

  it("preserves allowed workbench actions and conditional session reads", async () => {
    globalThis.fetch = async () => Response.json({ session: { id: "demo" }, events: [] });
    const headers = { "X-Tuka-Target-URL": "https://93.184.216.34", "X-Tuka-Target-Token": "instance-token" };
    for (const [method, path] of [
      ["PATCH", "sessions/demo/navigation"],
      ["POST", "sessions/demo/questions/question-1/answer"],
      ["POST", "sessions/demo/compact"],
      ["POST", "sessions/demo/rollback"],
      ["PUT", "settings/model-choice"],
      ["PUT", "memories/files/notes/我的笔记.md"],
      ["DELETE", "feishu/bind"],
      ["POST", "schedules/123/run"],
    ]) {
      const req = new Request(`https://web.example.com/api/agent/tuka/${path}`, { method, headers });
      const response = await action(makeActionArgs(req, path));
      assert.equal(response.status, 200, path);
    }
    const req = new Request("https://web.example.com/api/agent/tuka/sessions/demo", { headers });
    const first = await loader(makeLoaderArgs(req, "sessions/demo"));
    assert.equal(first.status, 200);
    const etag = first.headers.get("ETag");
    assert.ok(etag);
    req.headers.set("If-None-Match", etag);
    const second = await loader(makeLoaderArgs(req, "sessions/demo"));
    assert.equal(second.status, 304);
  });

  it("does not follow or expose upstream redirects", async () => {
    globalThis.fetch = async () => Response.redirect("https://other.example.com");
    const req = new Request("https://web.example.com/api/agent/tuka/models", {
      headers: { "X-Tuka-Target-URL": "https://93.184.216.34", "X-Tuka-Target-Token": "instance-token" },
    });
    const resp = await loader(makeLoaderArgs(req, "models"));
    assert.equal(resp.status, 502);
    assert.equal(resp.headers.get("Location"), null);
  });
});

describe("tuka-proxy with reverse proxy prefix", () => {
  it("forwards health, capabilities, media, SSE and uploads under the instance prefix", async () => {
    const calls: Array<{ url: string; method: string; auth: string | null; hasBody: boolean; duplex?: string }> = [];
    globalThis.fetch = (async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const headers = new Headers(init?.headers);
      calls.push({
        url,
        method: init?.method ?? "GET",
        auth: headers.get("Authorization"),
        hasBody: init?.body !== undefined && init?.body !== null,
        duplex: (init as { duplex?: string } | undefined)?.duplex,
      });
      if (url.endsWith("/api/chat/events")) {
        const stream = new ReadableStream({
          start(controller) {
            controller.enqueue(new TextEncoder().encode("data: one\n\n"));
            controller.close();
          },
        });
        return new Response(stream, {
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
        });
      }
      if (url.includes("/api/chat/media/")) {
        return new Response(new Uint8Array([1, 2, 3]), {
          status: 200,
          headers: {
            "Content-Type": "image/png",
            "Content-Disposition": 'inline; filename="a.png"',
            ETag: '"etag-1"',
          },
        });
      }
      if (url.endsWith("/healthz")) {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("/api/chat/media?") || url.endsWith("/api/chat/media")) {
        return new Response(JSON.stringify({ media: { id: "abc" } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response(JSON.stringify({ app: "tuka", mode: "desktop" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }) as typeof fetch;

    const targetHeaders = {
      "X-Tuka-Target-URL": "https://93.184.216.34/workspaces/home-pc",
      "X-Tuka-Target-Token": "instance-token",
    };

    const healthResp = await loader(
      makeLoaderArgs(
        new Request("https://web.example.com/api/agent/tuka/healthz", { headers: targetHeaders }),
        "healthz",
      ),
    );
    assert.equal(healthResp.status, 200);
    assert.equal(calls[0].url, "https://93.184.216.34/workspaces/home-pc/healthz");

    const capResp = await loader(
      makeLoaderArgs(
        new Request("https://web.example.com/api/agent/tuka/capabilities", { headers: targetHeaders }),
        "capabilities",
      ),
    );
    assert.equal(capResp.status, 200);
    assert.equal(calls[1].url, "https://93.184.216.34/workspaces/home-pc/api/chat/capabilities");
    assert.equal(calls[1].auth, "Bearer instance-token");

    const mediaResp = await loader(
      makeLoaderArgs(
        new Request("https://web.example.com/api/agent/tuka/media/abc?w=320", { headers: targetHeaders }),
        "media/abc",
      ),
    );
    assert.equal(mediaResp.status, 200);
    assert.equal(calls[2].url, "https://93.184.216.34/workspaces/home-pc/api/chat/media/abc?w=320");
    assert.equal(mediaResp.headers.get("Content-Disposition"), 'inline; filename="a.png"');
    assert.equal(mediaResp.headers.get("ETag"), '"etag-1"');
    assert.deepEqual([...new Uint8Array(await mediaResp.arrayBuffer())], [1, 2, 3]);

    const sseResp = await loader(
      makeLoaderArgs(
        new Request("https://web.example.com/api/agent/tuka/events", { headers: targetHeaders }),
        "events",
      ),
    );
    assert.equal(sseResp.status, 200);
    assert.equal(calls[3].url, "https://93.184.216.34/workspaces/home-pc/api/chat/events");
    assert.equal(
      sseResp.headers.get("Cache-Control"),
      "no-cache, no-store, no-transform",
    );
    assert.equal(sseResp.headers.get("X-Accel-Buffering"), "no");
    assert.equal(await sseResp.text(), "data: one\n\n");

    const body = JSON.stringify({ message: "hello" });
    const uploadResp = await action(
      makeActionArgs(
        new Request("https://web.example.com/api/agent/tuka/run_sse", {
          method: "POST",
          headers: {
            ...targetHeaders,
            "Content-Type": "application/json",
            "Last-Event-ID": "evt-7",
          },
          body,
        }),
        "run_sse",
      ),
    );
    assert.equal(uploadResp.status, 200);
    assert.equal(calls[4].url, "https://93.184.216.34/workspaces/home-pc/api/chat/run_sse");
    assert.equal(calls[4].method, "POST");
    assert.equal(calls[4].auth, "Bearer instance-token");
    assert.equal(calls[4].hasBody, true);
    assert.equal(calls[4].duplex, "half");
  });
});

it('only forwards async snapshot, output with cursor, and single cancel', async () => {
  const base = 'sessions/session-1/async-tasks';
  const id = 'f7006114-cdcb-4540-9233-4b7f80b464de';
  const output = `${base}/${id}/output`;
  const stop = `${base}/${id}/cancel`;
  const forwarded: string[] = [];
  globalThis.fetch = async (input) => { forwarded.push(String(input)); return Response.json({}); };
  for (const [method, path, expected] of [['GET',base,200],['GET',output,200],['POST',stop,200],['GET',stop,400],['POST',output,400],['POST',base,400],['GET',`${base}/other/output`,400]] as const) {
    const suffix = path === output ? '?stream=stderr&cursor=12&_tuka_target=ignored'
      : path === base ? `?subagentIds=${id}%2C${id}` : '';
    const req = new Request('https://example.com/api/agent/tuka/' + path + suffix, {method, headers: {'X-Tuka-Target-URL':'https://93.184.216.34:18789','X-Tuka-Target-Token':'fixture'}});
    const resp = method === 'GET' ? await loader(makeLoaderArgs(req,path)) : await action(makeActionArgs(req,path));
    assert.equal(resp.status, expected);
  }
  assert.equal(forwarded.length, 3);
  assert.equal(new URL(forwarded[0]).searchParams.get('subagentIds'), `${id},${id}`);
  assert.equal(new URL(forwarded[1]).search,'?stream=stderr&cursor=12');
});

it("streams raw task output and metadata only for GET", async () => {
  const path = "sessions/demo/async-tasks/f7006114-cdcb-4540-9233-4b7f80b464de/output/raw";
  const query = "?stream=stderr&stripAnsi=1&maxBytes=42";
  const headers = { "X-Tuka-Target-URL": "https://93.184.216.34", "X-Tuka-Target-Token": "fixture" };
  const metadata = {
    "X-Tuka-Total-Bytes": "50", "X-Tuka-From-Bytes": "8",
    "X-Tuka-Log-Truncated": "true", "X-Tuka-Logs-Expired": "false",
  };
  let calls = 0;
  globalThis.fetch = async (input) => {
    calls++;
    assert.equal(new URL(String(input)).search, query);
    return new Response("done", { headers: metadata });
  };
  const url = "https://example.com/api/agent/tuka/" + path + query;
  const resp = await loader(makeLoaderArgs(new Request(url, { headers }), path));
  assert.equal(await resp.text(), "done");
  assert.equal(resp.headers.get("Cache-Control"), "no-store");
  for (const [key, value] of Object.entries(metadata)) assert.equal(resp.headers.get(key), value);
  const invalid = path.replace(/[-a-f0-9]{36}/, "a".repeat(36));
  assert.equal((await loader(makeLoaderArgs(new Request(url, { headers }), invalid))).status, 400);
  for (const method of ["POST", "PUT", "DELETE", "HEAD"]) {
    const req = new Request(url, { method, headers });
    assert.equal((await action(makeActionArgs(req, path))).status, 400);
  }
  assert.equal(calls, 1);
});

it("allows only bounded GET subagent session paths", async () => {
  const base = "sessions/parent@1/subagent-sessions/";
  globalThis.fetch = async () => Response.json({ events: [] });
  for (const [method, path, expected] of [
    ["GET", base + "child-1.a_b:+", 200],
    ["POST", base + "child", 400],
    ["GET", base + "child/more", 400],
    ["GET", base + "bad!", 400],
    ["GET", base + "a".repeat(161), 400],
    ["GET", "sessions/bad!/subagent-sessions/child", 400],
  ] as const) {
    const request = new Request("https://example.com/api/agent/tuka/" + path, {
      method, headers: { "X-Tuka-Target-URL": "https://93.184.216.34:18789", "X-Tuka-Target-Token": "fixture" },
    });
    const response = method === "GET" ? await loader(makeLoaderArgs(request, path)) : await action(makeActionArgs(request, path));
    assert.equal(response.status, expected);
  }
});
