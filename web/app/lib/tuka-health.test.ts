import assert from "node:assert/strict";
import { describe, it, afterEach } from "node:test";

import {
  TUKA_PROXY_TARGET_QUERY_PARAM,
  TukaTimeoutError,
  probeTukaTarget,
  isImageWithinThumbnailBucket,
  resolveTukaAsset,
  subscribeTukaGlobalEvents,
  tukaFetch,
} from "~/lib/tuka-client";
import {
  computeHealthRetryDelayMs,
  computeSessionRetryDelayMs,
  formatTargetOnlineMeta,
  getCachedTargetHealth,
  isConnectivityFailure,
  nextOnlineHealthCheckDelayMs,
  probeAndCacheTargetHealth,
  recordTargetHealth,
  shouldRefreshOnlineHealth,
} from "~/lib/tuka-health";
import {
  displayTargetEndpoint,
  parseRelayEndpointInfo,
  parseTukaConnectUri,
  type TukaTarget,
} from "~/lib/tuka-targets";
import { stripInternalProxyParams } from "~/routes/api/agent/tuka-proxy";

const sampleProxyTarget: TukaTarget = {
  id: "test-proxy-1",
  name: "Remote Tuka",
  baseUrl: "https://tuka.arloor.com",
  token: "b".repeat(64),
  connectionMode: "proxy",
  createdAt: 1,
};

describe("remote image assets", () => {
  it("uses distinct thumbnail and original paths and keys", () => {
    const source = "https://images.example/chart.png?a=1&b=2";
    const target = sampleProxyTarget;
    const original = resolveTukaAsset(source, target);
    const thumbnail = resolveTukaAsset(source, target, { thumbnailWidth: 960 });
    const path = `image_proxy?url=${encodeURIComponent(source)}`;
    assert.equal(original?.needsAuthFetch, true);
    assert.equal(original?.proxyPath, path);
    assert.equal(thumbnail?.originalProxyPath, path);
    assert.equal(thumbnail?.proxyPath, `${path}&w=960`);
    assert.equal(original?.cacheKey, `${target.id}:proxy:${source}:w0`);
    assert.equal(thumbnail?.cacheKey, `${target.id}:proxy:${source}:w960`);
  });

  it("checks both dimensions at the inclusive 1024px boundary", () => {
    assert.equal(isImageWithinThumbnailBucket({ width: 1024, height: 1 }), true);
    assert.equal(isImageWithinThumbnailBucket({ width: 1, height: 1024 }), true);
    assert.equal(isImageWithinThumbnailBucket({ width: 20, height: 1025 }), false);
    assert.equal(isImageWithinThumbnailBucket({ width: 1025, height: 20 }), false);
    assert.equal(isImageWithinThumbnailBucket({ width: 0, height: 1024 }), false);
    assert.equal(isImageWithinThumbnailBucket(), false);
  });
});

const originalFetch = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = originalFetch;
});

const sampleDirectTarget: TukaTarget = {
  id: "test-direct-1",
  name: "Local Tuka",
  baseUrl: "http://127.0.0.1:18789",
  token: "a".repeat(64),
  connectionMode: "direct",
  createdAt: 1,
};

describe("tuka-health backoff & classification", () => {
  it("computes exponential health retry delays capped at 30s", () => {
    assert.equal(computeHealthRetryDelayMs(0), 5_000);
    assert.equal(computeHealthRetryDelayMs(1), 5_000);
    assert.equal(computeHealthRetryDelayMs(2), 10_000);
    assert.equal(computeHealthRetryDelayMs(3), 20_000);
    assert.equal(computeHealthRetryDelayMs(4), 30_000);
    assert.equal(computeHealthRetryDelayMs(9), 30_000);
  });

  it("computes bounded session retry delays", () => {
    assert.equal(computeSessionRetryDelayMs(0), 1_200);
    assert.equal(computeSessionRetryDelayMs(1), 2_800);
    assert.equal(computeSessionRetryDelayMs(2), 0);
  });

  it("classifies connectivity errors accurately", () => {
    assert.equal(isConnectivityFailure(new TukaTimeoutError(5000)), true);
    assert.equal(isConnectivityFailure(new TypeError("Failed to fetch")), true);
    assert.equal(isConnectivityFailure(new Error("Bad Gateway"), 502), true);
    assert.equal(isConnectivityFailure(new Error("Timeout"), 504), true);
    assert.equal(isConnectivityFailure(new Error("Unauthorized"), 401), false);
    assert.equal(isConnectivityFailure(new Error("Not Found"), 404), false);
  });

  it("tracks cached health failures and invalidates when target config changes", () => {
    const f1 = recordTargetHealth(sampleDirectTarget, {
      status: "offline",
      error: "down",
    });
    assert.equal(f1.consecutiveFailures, 1);

    const f2 = recordTargetHealth(sampleDirectTarget, {
      status: "offline",
      error: "still down",
    });
    assert.equal(f2.consecutiveFailures, 2);

    const online = recordTargetHealth(sampleDirectTarget, {
      status: "online",
      error: null,
      latencyMs: 25,
    });
    assert.equal(online.consecutiveFailures, 0);
    assert.equal(getCachedTargetHealth(sampleDirectTarget)?.latencyMs, 25);

    const changedTarget: TukaTarget = {
      ...sampleDirectTarget,
      baseUrl: "http://127.0.0.1:19999",
    };
    assert.equal(getCachedTargetHealth(changedTarget), undefined);
  });
});

describe("tukaFetch & probeTukaTarget timeouts and classification", () => {
  it("distinguishes timeout (TukaTimeoutError) from caller abort", async () => {
    globalThis.fetch = ((_url: unknown, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener("abort", () => {
          const err = new Error("aborted");
          err.name = "AbortError";
          reject(err);
        });
      })) as typeof fetch;

    await assert.rejects(
      () => tukaFetch(sampleDirectTarget, "capabilities", { timeoutMs: 30 }),
      (err: unknown) => err instanceof TukaTimeoutError,
    );

    const callerController = new AbortController();
    setTimeout(() => callerController.abort(), 15);
    await assert.rejects(
      () =>
        tukaFetch(sampleDirectTarget, "capabilities", {
          signal: callerController.signal,
          timeoutMs: 5_000,
        }),
      (err: unknown) =>
        !(err instanceof TukaTimeoutError) &&
        (err as { name?: string })?.name === "AbortError",
    );
  });

  it("probes online, auth_error, and offline targets cleanly", async () => {
    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify({ app: "tuka", version: "1.2.3", mode: "desktop", features: {} }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      )) as typeof fetch;

    const okRes = await probeTukaTarget(sampleDirectTarget);
    assert.equal(okRes.status, "online");
    assert.equal(okRes.mode, "desktop");
    assert.equal(okRes.version, "1.2.3");

    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify({ code: "unauthorized", error: "实例 Token 无效" }),
        { status: 401, headers: { "Content-Type": "application/json" } },
      )) as typeof fetch;

    const authRes = await probeTukaTarget(sampleDirectTarget);
    assert.equal(authRes.status, "auth_error");
    assert.equal(authRes.error, "实例 Token 无效");

    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify({ code: "upstream_timeout", error: "连接目标 Tuka 超时" }),
        { status: 504, headers: { "Content-Type": "application/json" } },
      )) as typeof fetch;

    const offRes = await probeTukaTarget(sampleDirectTarget);
    assert.equal(offRes.status, "offline");
    assert.equal(offRes.timedOut, true);
  });

  it("evaluates online health refresh age and next heartbeat delay", () => {
    assert.equal(shouldRefreshOnlineHealth(null, 10_000, 5_000), true);
    assert.equal(shouldRefreshOnlineHealth(8_000, 10_000, 5_000), false);
    assert.equal(shouldRefreshOnlineHealth(5_000, 10_000, 5_000), true);
    assert.equal(shouldRefreshOnlineHealth(12_000, 10_000, 5_000), true);

    assert.equal(nextOnlineHealthCheckDelayMs(null, 50_000, 20_000), 20_000);
    assert.equal(nextOnlineHealthCheckDelayMs(45_000, 50_000, 20_000), 15_000);
    assert.equal(nextOnlineHealthCheckDelayMs(20_000, 50_000, 20_000), 1_000);
    assert.equal(nextOnlineHealthCheckDelayMs(60_000, 50_000, 20_000), 20_000);
  });

  it("throws TukaTimeoutError when global SSE stream stalls past idleTimeoutMs", async () => {
    globalThis.fetch = (async () => {
      const stalledStream = new ReadableStream<Uint8Array>({
        start() {
          // Never enqueues chunks to simulate half-open TCP connection.
        },
      });
      return new Response(stalledStream, {
        status: 200,
        headers: { "Content-Type": "text/event-stream" },
      });
    }) as typeof fetch;

    const controller = new AbortController();
    let opened = false;
    await assert.rejects(
      () =>
        subscribeTukaGlobalEvents(
          sampleDirectTarget,
          () => {},
          controller.signal,
          {
            onOpen: () => {
              opened = true;
            },
            idleTimeoutMs: 40,
          },
        ),
      (err: unknown) => err instanceof TukaTimeoutError,
    );
    assert.equal(opened, true);
  });

  it("isolates proxy URLs per target and defaults cache to no-store so targets cannot lock each other", async () => {
    const seen: Array<{ url: string; cache: RequestCache | undefined; headerUrl: string | null }> = [];
    const macTarget: TukaTarget = {
      id: "tuka-mac-1",
      name: "K2DL2LJX3X",
      baseUrl: "https://tuka-mac.arloor.com",
      token: "mac-token",
      connectionMode: "proxy",
      createdAt: 2,
    };
    const winTarget: TukaTarget = {
      id: "tuka-win-1",
      name: "ganghuan-windows",
      baseUrl: "https://tuka.arloor.com",
      token: "win-token",
      connectionMode: "proxy",
      createdAt: 3,
    };

    globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
      const url = String(input);
      const headers = new Headers(init?.headers);
      seen.push({
        url,
        cache: init?.cache,
        headerUrl: headers.get("X-Tuka-Target-URL"),
      });
      if (headers.get("X-Tuka-Target-URL") === "https://tuka.arloor.com") {
        // Simulate unreachable hanging target until timeout abort.
        return new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => {
            const err = new Error("aborted");
            err.name = "AbortError";
            reject(err);
          });
        });
      }
      return new Response(
        JSON.stringify({ app: "tuka", version: "1.0.0", mode: "desktop", features: {} }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }) as typeof fetch;

    const otherProxyTarget: TukaTarget = {
      ...sampleProxyTarget,
      id: "tuka-other-1",
      baseUrl: "https://other-tuka.arloor.com",
      token: "other-token",
    };
    const [otherEntry, macEntry, winEntry] = await Promise.all([
      probeAndCacheTargetHealth(otherProxyTarget, { timeoutMs: 60 }),
      probeAndCacheTargetHealth(macTarget, { timeoutMs: 60 }),
      probeAndCacheTargetHealth(winTarget, { timeoutMs: 60 }),
    ]);

    assert.equal(otherEntry?.status, "online");
    assert.equal(macEntry?.status, "online");
    assert.equal(winEntry?.status, "offline");
    assert.equal(seen.length, 3);
    assert.equal(new Set(seen.map((item) => item.url)).size, 3);
    for (const item of seen) {
      assert.equal(item.cache, "no-store");
      assert.ok(item.url.includes(`${TUKA_PROXY_TARGET_QUERY_PARAM}=`));
    }
  });

  it("preserves existing query params when appending proxy target param and strips it cleanly on proxy", async () => {
    let capturedUrl = "";
    globalThis.fetch = (async (input: unknown) => {
      capturedUrl = String(input);
      return new Response("{}", { status: 200 });
    }) as typeof fetch;

    await tukaFetch(sampleProxyTarget, "sessions?limit=30&archived=false");
    assert.equal(
      capturedUrl,
      `/api/agent/tuka/sessions?limit=30&archived=false&${TUKA_PROXY_TARGET_QUERY_PARAM}=${encodeURIComponent(sampleProxyTarget.id)}`,
    );

    assert.equal(
      stripInternalProxyParams(`?${TUKA_PROXY_TARGET_QUERY_PARAM}=tuka-123`),
      "",
    );
    assert.equal(
      stripInternalProxyParams(
        `?limit=30&archived=false&${TUKA_PROXY_TARGET_QUERY_PARAM}=tuka-123`,
      ),
      "?limit=30&archived=false",
    );
    assert.equal(
      stripInternalProxyParams(
        `?path=notes%2Fmy%20note.md&${TUKA_PROXY_TARGET_QUERY_PARAM}=tuka-123&w=960`,
      ),
      "?path=notes%2Fmy%20note.md&w=960",
    );
  });

  it("restores previous cached health status when an in-flight probe is aborted", async () => {
    const abortTarget: TukaTarget = {
      ...sampleDirectTarget,
      id: "test-abort-restore",
    };
    recordTargetHealth(abortTarget, {
      status: "online",
      error: null,
      latencyMs: 18,
    });

    globalThis.fetch = ((_url: unknown, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener("abort", () => {
          const err = new Error("aborted");
          err.name = "AbortError";
          reject(err);
        });
      })) as typeof fetch;

    const controller = new AbortController();
    const pending = probeAndCacheTargetHealth(abortTarget, {
      signal: controller.signal,
      timeoutMs: 5_000,
      markChecking: true,
    });
    assert.equal(getCachedTargetHealth(abortTarget)?.status, "checking");
    controller.abort();
    const res = await pending;
    assert.equal(res, null);
    assert.equal(getCachedTargetHealth(abortTarget)?.status, "online");
    assert.equal(getCachedTargetHealth(abortTarget)?.latencyMs, 18);
  });
});

describe("direct target base path prefixes", () => {
  const prefixedTarget: TukaTarget = {
    id: "direct-home-pc",
    name: "Home PC",
    baseUrl: "https://proxy.example.com/workspaces/home-pc",
    token: "b".repeat(64),
    connectionMode: "direct",
    createdAt: 2,
  };
  const rootTarget: TukaTarget = {
    ...prefixedTarget,
    id: "direct-root",
    baseUrl: "https://proxy.example.com",
    token: "c".repeat(64),
  };

  it("keeps custom prefixes for direct health, capabilities, media and pairing URLs", async () => {
    const urls: Array<{ url: string; auth: string | null }> = [];
    globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
      const url = String(input);
      const headers = new Headers(init?.headers);
      urls.push({ url, auth: headers.get("Authorization") });
      if (url.endsWith("/healthz")) {
        return new Response(JSON.stringify({ ok: true, app: "tuka" }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response(
        JSON.stringify({ app: "tuka", version: "1.2.3", mode: "desktop", features: {} }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }) as typeof fetch;

    const health = await probeTukaTarget(prefixedTarget);
    assert.equal(health.status, "online");
    assert.deepEqual(
      urls.map((u) => u.url),
      ["https://proxy.example.com/workspaces/home-pc/api/chat/capabilities"],
    );
    assert.equal(urls[0].auth, `Bearer ${prefixedTarget.token}`);

    urls.length = 0;
    await tukaFetch(prefixedTarget, "healthz");
    await tukaFetch(prefixedTarget, "media/abc?w=320");
    assert.deepEqual(
      urls.map((u) => u.url),
      [
        "https://proxy.example.com/workspaces/home-pc/healthz",
        "https://proxy.example.com/workspaces/home-pc/api/chat/media/abc?w=320",
      ],
    );
    assert.equal(urls[1].auth, `Bearer ${prefixedTarget.token}`);

    const rootAsset = resolveTukaAsset("tuka-media://abc", rootTarget, {
      thumbnailWidth: 640,
    });
    assert.equal(
      rootAsset?.directUrl,
      `https://proxy.example.com/api/chat/media/abc?w=640&token=${rootTarget.token}`,
    );
    assert.notEqual(rootTarget.token, prefixedTarget.token);
    const prefixedAsset = resolveTukaAsset("/api/chat/media/abc", prefixedTarget, {
      thumbnailWidth: 640,
    });
    assert.equal(
      prefixedAsset?.directUrl,
      `https://proxy.example.com/workspaces/home-pc/api/chat/media/abc?w=640&token=${prefixedTarget.token}`,
    );

    const parsed = parseTukaConnectUri(
      `tuka://connect?v=1&url=${encodeURIComponent("https://proxy.example.com/workspaces/home-pc/")}&token=${"b".repeat(64)}`,
    );
    assert.equal(parsed?.baseUrl, "https://proxy.example.com/workspaces/home-pc");

    // Root and prefixed targets stay isolated in the health cache.
    const cached = await probeAndCacheTargetHealth(prefixedTarget);
    assert.equal(cached?.status, "online");
    assert.equal(getCachedTargetHealth(prefixedTarget)?.status, "online");
    assert.equal(getCachedTargetHealth(rootTarget), undefined);
  });
});

describe("v2 relay pairing", () => {
  const pin = "c".repeat(64);
  const baseUrl = `https://relay.example/i/${pin}`;
  const link = `tuka://connect?v=2&url=${encodeURIComponent(baseUrl)}&pair=${"d".repeat(64)}`;

  it("generates independent device credentials and keeps them out of media URLs", () => {
    const parsed = parseTukaConnectUri(link)!;
    assert.ok(parsed.token.startsWith(`t2.${pin}.`));
    assert.notEqual(parsed.token, parseTukaConnectUri(link)?.token);
    const target: TukaTarget = {
      id: "relay-1",
      name: parsed.name,
      baseUrl: parsed.baseUrl,
      token: parsed.token,
      connectionMode: "direct",
      createdAt: 1,
    };
    const asset = resolveTukaAsset("tuka-media://abc", target)!;
    assert.equal(asset.needsAuthFetch, true);
    assert.ok(!JSON.stringify(asset).includes(parsed.token));
    assert.equal(parseTukaConnectUri(link + "&v=1"), null);
    assert.equal(parseTukaConnectUri(link + "&token=legacy"), null);
    assert.equal(parseTukaConnectUri(link.replace("https", "http")), null);
  });

  it("formats relay endpoint summary and online meta as end-to-end encrypted", () => {
    const parsed = parseTukaConnectUri(link)!;
    assert.equal(parsed.version, "2");
    assert.deepEqual(parseRelayEndpointInfo(baseUrl), {
      host: "relay.example",
      fingerprint: pin,
    });
    const target: TukaTarget = {
      id: "relay-1",
      name: parsed.name,
      baseUrl: parsed.baseUrl,
      token: parsed.token,
      connectionMode: "direct",
      createdAt: 1,
    };
    assert.equal(
      displayTargetEndpoint(target),
      `relay.example · 指纹 ${"c".repeat(8)}…${"c".repeat(4)}`,
    );
    assert.equal(
      formatTargetOnlineMeta(target, {
        targetId: target.id,
        targetKey: "k",
        status: "online",
        error: null,
        latencyMs: 38,
        checkedAt: Date.now(),
        consecutiveFailures: 0,
      }),
      "在线 · 端到端加密 (38ms)",
    );
  });

  it("fails closed on a mismatched target even when proxy mode was saved", async () => {
    const target: TukaTarget = {
      id: "relay-1",
      name: "relay",
      baseUrl: "https://wrong.example/i/bad",
      token: parseTukaConnectUri(link)!.token,
      connectionMode: "direct",
      createdAt: 1,
    };
    await assert.rejects(tukaFetch(target, "models"), /设备身份不匹配/);
  });
});
