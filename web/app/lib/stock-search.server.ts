import { isValidStockCode } from "~/lib/stock-code";

export interface StockCodeSuggestion {
    code: string;
    name: string;
}

interface EastmoneyCodetableItem {
    code?: string;
    shortName?: string;
    market?: number;
    securityTypeName?: string;
}

interface EastmoneyCodetableResponse {
    code?: string;
    msg?: string;
    result?: EastmoneyCodetableItem[] | null;
}

// searchapi.eastmoney.com 的部分节点会对任意查询返回陈旧的 JSONP 缓存，
// 服务端改用 search-codetable 端点（纯 JSON，字段等价）。
const SEARCH_API_BASE_URL = "https://search-codetable.eastmoney.com/codetable/search/web";
const MAX_RAW_RESULTS = 10;
const MAX_RESULTS = 5;

export function containsHanCharacter(value: string): boolean {
    return /[\u3400-\u9fff]/.test(value);
}

function normalizeMarketPrefix(item: EastmoneyCodetableItem): "sh" | "sz" | "bj" | "hk" | null {
    const securityTypeName = (item.securityTypeName ?? "").trim();
    const market = item.market;

    if (securityTypeName === "京A") {
        return "bj";
    }

    if (securityTypeName === "港股" || market === 116) {
        return "hk";
    }

    if (securityTypeName === "沪A" || securityTypeName === "科创板") {
        return "sh";
    }

    if (securityTypeName === "深A" || securityTypeName === "创业板") {
        return "sz";
    }

    return null;
}

function parseStockSearchResult(item: EastmoneyCodetableItem): StockCodeSuggestion | null {
    const rawCode = (item.code ?? "").trim();
    const name = (item.shortName ?? "").trim();

    if (!rawCode || !name) {
        return null;
    }

    const marketPrefix = normalizeMarketPrefix(item);
    if (!marketPrefix) {
        return null;
    }

    const fullCode = `${marketPrefix}${rawCode}`.toLowerCase();
    if (!isValidStockCode(fullCode)) {
        return null;
    }

    return {
        code: fullCode,
        name,
    };
}

export async function searchStockCodes(
    query: string,
    signal?: AbortSignal,
): Promise<StockCodeSuggestion[]> {
    const normalizedQuery = query.trim();
    if (!normalizedQuery) {
        return [];
    }

    if (!containsHanCharacter(normalizedQuery)) {
        return [];
    }

    const url = new URL(SEARCH_API_BASE_URL);
    url.searchParams.set("client", "web");
    url.searchParams.set("clientType", "webSuggest");
    url.searchParams.set("clientVersion", "lastest");
    url.searchParams.set("keyword", normalizedQuery);
    url.searchParams.set("pageIndex", "1");
    url.searchParams.set("pageSize", String(MAX_RAW_RESULTS));
    url.searchParams.set("securityFilter", "");

    const response = await fetch(url.toString(), {
        method: "GET",
        headers: {
            Referer: "https://www.eastmoney.com/",
            "User-Agent": "Mozilla/5.0",
        },
        signal,
    });

    if (!response.ok) {
        throw new Error(`搜索请求失败: ${response.status}`);
    }

    const payload = (await response.json()) as EastmoneyCodetableResponse;
    const rawResults = payload.result ?? [];

    const uniqueByCode = new Map<string, StockCodeSuggestion>();
    for (const item of rawResults) {
        const parsed = parseStockSearchResult(item);
        if (!parsed) {
            continue;
        }

        if (!uniqueByCode.has(parsed.code)) {
            uniqueByCode.set(parsed.code, parsed);
        }
    }

    const exactNameMatches: StockCodeSuggestion[] = [];
    const otherMatches: StockCodeSuggestion[] = [];

    for (const item of uniqueByCode.values()) {
        if (item.name === normalizedQuery) {
            exactNameMatches.push(item);
        } else {
            otherMatches.push(item);
        }
    }

    return [...exactNameMatches, ...otherMatches].slice(0, MAX_RESULTS);
}
