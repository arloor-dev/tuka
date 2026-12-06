const STOCK_CODE_WITH_MARKET_REGEX = /^(sh|sz|bj|hk)[a-z0-9]+$/i;
const DIGITS_ONLY_REGEX = /^\d+$/;

export function isValidStockCode(code: string): boolean {
  return STOCK_CODE_WITH_MARKET_REGEX.test(code.trim());
}

function inferAStockPrefix(code: string): "sh" | "sz" | "bj" | null {
  if (/^(4|8|920)/.test(code)) {
    return "bj";
  }

  if (/^(5|6|9)/.test(code)) {
    return "sh";
  }

  if (/^(0|2|3)/.test(code)) {
    return "sz";
  }

  return null;
}

export function normalizeStockCode(code: string): string | null {
  const normalizedCode = code.trim().toLowerCase();

  if (!normalizedCode) {
    return null;
  }

  if (isValidStockCode(normalizedCode)) {
    return normalizedCode;
  }

  if (!DIGITS_ONLY_REGEX.test(normalizedCode)) {
    return null;
  }

  if (normalizedCode.length === 6) {
    const prefix = inferAStockPrefix(normalizedCode);
    return prefix ? `${prefix}${normalizedCode}` : null;
  }

  if (normalizedCode.length <= 5) {
    return `hk${normalizedCode.padStart(5, "0")}`;
  }

  return null;
}
