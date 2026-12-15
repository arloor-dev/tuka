import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";
import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import { commitSession, getSession } from "~/lib/sessions.server";
import { action, loader } from "~/routes/api/agent/tuka-proxy";

const originalFetch = globalThis.fetch;
const originalDefaultUrl = process.env.TUKA_DEFAULT_URL;
const originalDefaultToken = process.env.TUKA_DEFAULT_TOKEN;

afterEach(() => {
  globalThis.fetch = originalFetch;
  if (originalDefaultUrl === undefined) {
    delete process.env.TUKA_DEFAULT_URL;
  } else {
    process.env.TUKA_DEFAULT_URL = originalDefaultUrl;
  }
  if (originalDefaultToken === undefined) {
    delete process.env.TUKA_DEFAULT_TOKEN;
  } else {
    process.env.TUKA_DEFAULT_TOKEN = originalDefaultToken;
  }
});

async function makeSessionCookie(userId: string): Promise<string> {
  const session = await getSession();
  session.set("userId", userId);
  session.set("email", userId);
  session.set("username", userId.split("@")[0] || "user");
  session.set("id", "42");
  const setCookie = await commitSession(session);
  return setCookie.split(";")[0];
}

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

describe("tuka-proxy user identity forwarding", () => {
  it("passes authenticated X-Tuke-User-ID to default cloud Tuka and ignores spoofed header", async () => {
    process.env.TUKA_DEFAULT_URL = "http://cloud-tuka.internal:18789";
    process.env.TUKA_DEFAULT_TOKEN = "cloud-secret-token";

    const calls: Array<{ url: string; headers: Headers; method: string }> = [];
    globalThis.fetch = (async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      calls.push({
        url,
        headers: new Headers(init?.headers),
        method: init?.method ?? "GET",
      });
      return new Response(JSON.stringify({ index: "MEMORY.md", notes: [] }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }) as typeof fetch;

    const cookie = await makeSessionCookie("alice@example.com");
    const getReq = new Request("https://tuke.arloor.com/api/agent/tuka/memories?_tuka_target=default-cloud-tuka", {
      method: "GET",
      headers: {
        Cookie: cookie,
        "X-Tuke-User-ID": "spoofed@example.com",
      },
    });
    const getResp = await loader(makeLoaderArgs(getReq, "memories"));
    assert.equal(getResp.status, 200);
    assert.equal(getResp.headers.get("Vary"), "Cookie, X-Tuka-Target-URL");
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "http://cloud-tuka.internal:18789/api/chat/memories");
    assert.equal(calls[0].headers.get("Authorization"), "Bearer cloud-secret-token");
    assert.equal(calls[0].headers.get("X-Tuke-User-ID"), "alice@example.com");

    const catalog = new Request("https://tuke.arloor.com/api/agent/tuka/model-catalog?provider=opencode-go&_tuka_target=default-cloud-tuka", {
      headers: { Cookie: cookie },
    });
    assert.equal((await loader(makeLoaderArgs(catalog, "model-catalog"))).status, 200);
    assert.equal(calls[1].url, "http://cloud-tuka.internal:18789/api/chat/model-catalog?provider=opencode-go");

    const postReq = new Request("https://tuke.arloor.com/api/agent/tuka/run_sse", {
      method: "POST",
      headers: {
        Cookie: cookie,
        "Content-Type": "application/json",
        "X-Tuke-User-ID": "spoofed@example.com",
      },
      body: JSON.stringify({ message: "记住我喜欢红茶" }),
    });
    const postResp = await action(makeActionArgs(postReq, "run_sse"));
    assert.equal(postResp.status, 200);
    assert.equal(calls.length, 3);
    assert.equal(calls[2].url, "http://cloud-tuka.internal:18789/api/chat/run_sse");
    assert.equal(calls[2].headers.get("Authorization"), "Bearer cloud-secret-token");
    assert.equal(calls[2].headers.get("X-Tuke-User-ID"), "alice@example.com");
  });

  it("does not forward X-Tuke-User-ID when proxying a custom Tuka target", async () => {
    process.env.TUKA_DEFAULT_URL = "http://cloud-tuka.internal:18789";
    process.env.TUKA_DEFAULT_TOKEN = "cloud-secret-token";

    const calls: Array<{ url: string; headers: Headers }> = [];
    globalThis.fetch = (async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      calls.push({ url, headers: new Headers(init?.headers) });
      return new Response(JSON.stringify({ index: "MEMORY.md", notes: [] }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }) as typeof fetch;

    const cookie = await makeSessionCookie("alice@example.com");
    const req = new Request("https://tuke.arloor.com/api/agent/tuka/memories", {
      method: "GET",
      headers: {
        Cookie: cookie,
        "X-Tuka-Target-URL": "https://93.184.216.34:18789",
        "X-Tuka-Target-Token": "custom-target-token",
        "X-Tuke-User-ID": "spoofed@example.com",
      },
    });
    const resp = await loader(makeLoaderArgs(req, "memories"));
    assert.equal(resp.status, 200);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "https://93.184.216.34:18789/api/chat/memories");
    assert.equal(calls[0].headers.get("Authorization"), "Bearer custom-target-token");
    assert.equal(calls[0].headers.get("X-Tuke-User-ID"), null);
  });

  it("rejects unauthenticated requests before touching upstream", async () => {
    process.env.TUKA_DEFAULT_URL = "http://cloud-tuka.internal:18789";
    process.env.TUKA_DEFAULT_TOKEN = "cloud-secret-token";

    let fetchCalled = false;
    globalThis.fetch = (async () => {
      fetchCalled = true;
      return new Response("unexpected", { status: 500 });
    }) as typeof fetch;

    const req = new Request("https://tuke.arloor.com/api/agent/tuka/memories", {
      method: "GET",
    });
    const resp = await loader(makeLoaderArgs(req, "memories"));
    assert.equal(resp.status, 401);
    assert.equal(fetchCalled, false);
  });
});
