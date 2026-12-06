interface EastmoneyBreadthResponse {
  data?: {
    diff?: Array<{
      f12?: string;
      f14?: string;
      f104?: number | string;
      f105?: number | string;
    }>;
  };
}

export interface MarketBreadthStats {
  shRiseCount?: number;
  shFallCount?: number;
  szRiseCount?: number;
  szFallCount?: number;
  bjRiseCount?: number;
  bjFallCount?: number;
}

const MARKET_BREADTH_URL =
  "https://push2.eastmoney.com/api/qt/ulist.np/get?secids=1.000001,0.399001,0.899050&fields=f12,f14,f104,f105";
const CACHE_TTL_MS = 60_000;

let marketBreadthCache: {
  data: MarketBreadthStats;
  expiresAt: number;
} | null = null;

function toCount(value: number | string | undefined): number | undefined {
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }

  if (typeof value === "string") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) {
      return parsed;
    }
  }

  return undefined;
}

export async function fetchMarketBreadth(): Promise<MarketBreadthStats> {
  const now = Date.now();
  if (marketBreadthCache && marketBreadthCache.expiresAt > now) {
    return marketBreadthCache.data;
  }

  try {
    const response = await fetch(MARKET_BREADTH_URL, {
      headers: {
        Referer: "https://quote.eastmoney.com/",
        "User-Agent": "Mozilla/5.0",
      },
    });

    if (!response.ok) {
      throw new Error(`请求失败: ${response.status}`);
    }

    const payload = (await response.json()) as EastmoneyBreadthResponse;
    const diff = payload.data?.diff ?? [];
    const shRecord = diff.find((item) => item.f12 === "000001");
    const szRecord = diff.find((item) => item.f12 === "399001");
    const bjRecord = diff.find((item) => item.f12 === "899050");

    if (!shRecord || !szRecord) {
      throw new Error("未找到沪深指数涨跌家数数据");
    }

    const marketBreadth = {
      shRiseCount: toCount(shRecord.f104),
      shFallCount: toCount(shRecord.f105),
      szRiseCount: toCount(szRecord.f104),
      szFallCount: toCount(szRecord.f105),
      bjRiseCount: toCount(bjRecord?.f104),
      bjFallCount: toCount(bjRecord?.f105),
    };

    marketBreadthCache = {
      data: marketBreadth,
      expiresAt: now + CACHE_TTL_MS,
    };

    return marketBreadth;
  } catch (error) {
    console.error("获取沪深涨跌家数失败:", error);

    if (marketBreadthCache) {
      return marketBreadthCache.data;
    }

    return {};
  }
}
