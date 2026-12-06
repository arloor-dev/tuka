import assert from "node:assert/strict";
import { describe, it, afterEach } from "node:test";

import {
  TukaTimeoutError,
  probeTukaTarget,
  subscribeTukaGlobalEvents,
  tukaFetch,
} from "~/lib/tuka-client";
import {
  computeHealthRetryDelayMs,
  computeSessionRetryDelayMs,
  getCachedTargetHealth,
  isConnectivityFailure,
  nextOnlineHealthCheckDelayMs,
  recordTargetHealth,
  shouldRefreshOnlineHealth,
} from "~/lib/tuka-health";
import type { TukaTarget } from "~/lib/tuka-targets";

const originalFetch = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = originalFetch;
});

const sampleDirectTarget: TukaTarget = {
  id: "test-direct-1",
  name: "Local Tuka",
  baseUrl: "http://127.0.0.1:18789",
  token: "a".repeat(64),
  isDefault: false,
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
        JSON.stringify({ code: "auth_required", error: "请先登录" }),
        { status: 401, headers: { "Content-Type": "application/json" } },
      )) as typeof fetch;

    const authRes = await probeTukaTarget(sampleDirectTarget);
    assert.equal(authRes.status, "auth_error");
    assert.equal(authRes.requiresLogin, true);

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
});
